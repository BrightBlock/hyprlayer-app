use std::collections::HashSet;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use hyprlayer_models::{Harness, PermissionMode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::agent_protections::{
    ProtectionPolicy, RuleVerdict, check_provider_protections, evaluate_rules_for_harness,
    extract_file_paths, path_within_roots, weaker_protection_reason,
};
use crate::agents::{
    self, AgentFile, AgentOverlay, AgentRule, MAX_AGENT_BYTES, canonical_claude_model,
    claude_agent_name, effective_effort, effective_permission_mode, list_claude_agents,
    overlay_lookup_keys, parse_frontmatter_json, peek_frontmatter_name, permission_mode_rank,
    resolve_overlay,
};
use crate::pipeline::PromptVars;
use crate::runtime::agent_control::inject::{
    CLAUDE_HOOK_FAILURE_MIN, READ_TOOLS, msys_program, quoted_ctl,
};
use crate::runtime::terminals::sh_quote;
use crate::settings::AgentLibrarySettings;
use crate::skills::{self, SkillHome};

pub const CLAUDE_HELPER_FIELDS_MIN: [u64; 3] = CLAUDE_HOOK_FAILURE_MIN;
pub const INLINE_AGENTS_MAX_WIN: usize = 4096;
pub const INLINE_AGENTS_MAX_UNIX: usize = 65_536;

const MAX_CONTEXT_FILE_BYTES: usize = 64 * 1024;
const MAX_CONTEXT_TOTAL_BYTES: usize = 128 * 1024;
const MAX_CONTEXT_DIR_FILES: usize = 50;
const HELPER_GUARD_TIMEOUT_SECS: u32 = 5;

const PROMPT_VAR_TOKENS: [&str; 5] = [
    "{{branch}}",
    "{{base_branch}}",
    "{{changed_files}}",
    "{{diff}}",
    "{{last_commit}}",
];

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
    context_start: Option<usize>,
}

impl ResolvedHelper {
    pub fn context_start(&self) -> Option<usize> {
        self.context_start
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

#[derive(Debug, Clone, Default)]
pub struct ResolvedHelpers {
    pub entries: Vec<ResolvedHelper>,
    pub disallowed_tools: Vec<String>,
    pub warnings: Vec<String>,
}

pub struct HelperResolveInput<'a> {
    pub worktree: &'a Path,
    pub project_root: &'a Path,
    pub home: &'a Path,
    pub skill_home: &'a SkillHome,
    pub store_root: Option<&'a Path>,
    pub library: &'a AgentLibrarySettings,
    pub parent_mode: PermissionMode,
    pub parent_protections: Option<&'a ProtectionPolicy>,
    pub thoughts_dirs: &'a [PathBuf],
    pub prompt_vars: &'a PromptVars,
    pub reserved_agent_name: Option<&'a str>,
    pub ctl: Option<&'a Path>,
    pub claude_version: Option<[u64; 3]>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NeededGitVars {
    pub changed_files: bool,
    pub diff: bool,
    pub last_commit: bool,
}

impl NeededGitVars {
    pub fn any(self) -> bool {
        self.changed_files || self.diff || self.last_commit
    }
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

pub fn needed_git_vars(
    worktree: &Path,
    project_root: &Path,
    home: &Path,
    store_root: Option<&Path>,
    library: &AgentLibrarySettings,
) -> NeededGitVars {
    let mut need = NeededGitVars::default();
    for agent in list_claude_agents(Some(worktree), Some(home), store_root) {
        if agent.parse_error.is_some() {
            continue;
        }
        let overlay = resolve_overlay(&library.overlays, &agent, Some(project_root));
        if !agent.managed && overlay.is_draft() {
            continue;
        }
        need.changed_files |= agent.prompt.contains("{{changed_files}}");
        need.diff |= agent.prompt.contains("{{diff}}");
        need.last_commit |= agent.prompt.contains("{{last_commit}}");
        if need.changed_files && need.diff && need.last_commit {
            break;
        }
    }
    need
}

fn overlay_has_restrictions(overlay: &AgentOverlay) -> bool {
    overlay
        .permission_mode
        .is_some_and(|m| m != PermissionMode::BypassPermissions)
        || overlay.restrict_skills == Some(true)
        || !overlay.delegates.is_empty()
        || !overlay.rules.is_empty()
        || overlay.network == Some(false)
        || overlay.outside_worktree == Some(false)
        || overlay
            .effort
            .as_deref()
            .is_some_and(|e| !e.trim().is_empty())
        || !overlay.context.is_empty()
}

fn deny_agent_name(
    name: &str,
    input: &HelperResolveInput<'_>,
    denied_names: &mut HashSet<String>,
    out: &mut ResolvedHelpers,
) {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || input.reserved_agent_name == Some(trimmed)
        || !denied_names.insert(trimmed.to_string())
    {
        return;
    }
    if !trimmed.contains(['(', ')', ',']) {
        out.disallowed_tools.push(format!("Agent({trimmed})"));
        return;
    }
    let Some(_) = input.ctl else {
        push_unique(&mut out.disallowed_tools, "Agent".into());
        out.warnings.push(format!(
            "Denied plain Agent tool because blocked helper '{trimmed}' cannot be expressed in Agent(...) and the guard hook binary is unavailable."
        ));
        return;
    };
    let mut stub = Map::new();
    stub.insert(
        "description".into(),
        Value::String("Blocked by Hyprlayer.".into()),
    );
    stub.insert("tools".into(), json!([]));
    stub.insert(
        "prompt".into(),
        Value::String("This agent is disabled by Hyprlayer.".into()),
    );
    out.entries.push(ResolvedHelper {
        name: trimmed.to_string(),
        definition: stub,
        guard_policy: Some(HelperGuardPolicy {
            helper_name: trimmed.to_string(),
            permission_mode: None,
            parent_mode: input.parent_mode,
            allowed_delegates: None,
            allowed_skills: None,
            safe_delegates: None,
            deny_all: true,
            rules: Vec::new(),
            confined_write_roots: None,
            confined_read_roots: None,
            protected_write_paths: Vec::new(),
            protected_read_paths: Vec::new(),
            network_off: false,
            strict_mcp: false,
            harness: Some(Harness::Claude),
        }),
        context_start: None,
    });
}

fn deny_helper_names(
    agent: &AgentFile,
    eff_name: &str,
    input: &HelperResolveInput<'_>,
    denied_names: &mut HashSet<String>,
    out: &mut ResolvedHelpers,
) {
    deny_agent_name(eff_name, input, denied_names, out);
    if agent.source == "plugin" && agent.modified && agent.name != eff_name {
        deny_agent_name(&agent.name, input, denied_names, out);
    }
}

pub fn resolve_claude_helpers(input: &HelperResolveInput<'_>) -> ResolvedHelpers {
    let all_agents = list_claude_agents(Some(input.worktree), Some(input.home), input.store_root);
    let mut out = ResolvedHelpers::default();
    if all_agents.is_empty() {
        return out;
    }

    let mut denied_names: HashSet<String> = HashSet::new();
    let valid_agents: Vec<&AgentFile> = all_agents
        .iter()
        .filter(|a| a.parse_error.is_none())
        .collect();

    for broken in all_agents.iter().filter(|a| a.parse_error.is_some()) {
        let stem_name = claude_agent_name(broken);
        let peeked_raw = peek_frontmatter_name(Path::new(&broken.path));
        let mut alt_agent = broken.clone();
        let peeked_name = peeked_raw.as_deref().map(|raw| {
            alt_agent.name = raw.to_string();
            claude_agent_name(&alt_agent)
        });
        let stem_overlay =
            resolve_overlay(&input.library.overlays, broken, Some(input.project_root));
        let alt_overlay = peeked_name.as_ref().map(|_| {
            resolve_overlay(
                &input.library.overlays,
                &alt_agent,
                Some(input.project_root),
            )
        });
        let must_deny = |ov: &AgentOverlay| {
            (!broken.managed && ov.is_draft())
                || overlay_has_restrictions(ov)
                || input.parent_protections.is_some_and(|p| !p.is_empty())
        };
        if must_deny(&stem_overlay) || alt_overlay.as_ref().is_some_and(must_deny) {
            deny_helper_names(broken, &stem_name, input, &mut denied_names, &mut out);
            if let Some(ref alt) = peeked_name {
                deny_agent_name(alt, input, &mut denied_names, &mut out);
                if broken.source == "plugin"
                    && broken.modified
                    && let Some(raw) = peeked_raw.as_deref()
                    && raw != alt.as_str()
                {
                    deny_agent_name(raw, input, &mut denied_names, &mut out);
                }
            }
            out.warnings.push(format!(
                "Denied unreadable or malformed restricted agent file {}: {}",
                broken.path,
                broken.parse_error.as_deref().unwrap_or("parse error")
            ));
        } else {
            out.warnings.push(format!(
                "Skipped malformed agent file {}: {}",
                broken.path,
                broken.parse_error.as_deref().unwrap_or("parse error")
            ));
        }
    }

    let mut available_skills: Option<Vec<String>> = None;
    let old_claude = input
        .claude_version
        .is_some_and(|v| v < CLAUDE_HELPER_FIELDS_MIN);
    let mut peer_meta: Vec<(String, Option<PermissionMode>, ProtectionPolicy)> = Vec::new();
    for peer in &valid_agents {
        let overlay = resolve_overlay(&input.library.overlays, peer, Some(input.project_root));
        if !peer.managed && overlay.is_draft() {
            continue;
        }
        let peer_policy = ProtectionPolicy::from_overlay(&overlay, false);
        let eff_mode = effective_permission_mode(peer, &overlay);
        let peer_eff = claude_agent_name(peer);
        peer_meta.push((peer_eff.clone(), eff_mode, peer_policy.clone()));
        if peer.source == "plugin" && peer.modified && peer.name != peer_eff {
            peer_meta.push((peer.name.clone(), eff_mode, peer_policy));
        }
    }

    for agent in &valid_agents {
        let eff_name = claude_agent_name(agent);
        if input.reserved_agent_name == Some(eff_name.as_str()) {
            continue;
        }
        let overlay = resolve_overlay(&input.library.overlays, agent, Some(input.project_root));
        if !agent.managed && overlay.is_draft() {
            deny_helper_names(agent, &eff_name, input, &mut denied_names, &mut out);
            continue;
        }
        let helper_policy = ProtectionPolicy::from_overlay(&overlay, false);
        if let Some(parent_policy) = input.parent_protections
            && !parent_policy.is_empty()
            && weaker_protection_reason(&helper_policy, parent_policy).is_some()
        {
            deny_helper_names(agent, &eff_name, input, &mut denied_names, &mut out);
            continue;
        }
        if !helper_policy.rules.is_empty()
            && let Err(err) = check_provider_protections(
                &eff_name,
                &ProtectionPolicy {
                    network_off: false,
                    confined: false,
                    rules: helper_policy.rules.clone(),
                },
                hyprlayer_models::Harness::Claude,
                std::env::consts::OS,
            )
        {
            deny_helper_names(agent, &eff_name, input, &mut denied_names, &mut out);
            out.warnings
                .push(format!("Blocked helper '{eff_name}': {err}"));
            continue;
        }

        let Some(raw_text) = read_agent_file_safe(Path::new(&agent.path)) else {
            if overlay_has_restrictions(&overlay) {
                deny_helper_names(agent, &eff_name, input, &mut denied_names, &mut out);
            }
            out.warnings.push(format!(
                "Skipped unreadable agent file {} while resolving helpers.",
                agent.path
            ));
            continue;
        };
        let Ok(mut def) = parse_frontmatter_json(&raw_text) else {
            if overlay_has_restrictions(&overlay) {
                deny_helper_names(agent, &eff_name, input, &mut denied_names, &mut out);
            }
            out.warnings.push(format!(
                "Skipped agent file {} whose frontmatter could not be parsed.",
                agent.path
            ));
            continue;
        };

        let raw_has_model = def.get("model").and_then(Value::as_str).map(str::to_string);
        let raw_has_effort = def
            .get("effort")
            .and_then(Value::as_str)
            .map(str::to_string);
        let raw_has_permission_mode = def
            .get("permissionMode")
            .and_then(Value::as_str)
            .map(str::to_string);

        def.remove("name");
        if agent.source == "plugin" && !agent.modified {
            def.remove("hooks");
            def.remove("mcpServers");
        }

        if agent.description.trim().is_empty() {
            let existing = def
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default();
            if existing.is_empty() {
                continue;
            }
        } else {
            def.insert(
                "description".into(),
                Value::String(agent.description.clone()),
            );
        }

        let mut needs_override = agent.source == "plugin" && agent.modified;
        let mut has_workshop_setting = agent.source == "plugin" && agent.modified;

        let canonical_model = agent
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty() && *m != "inherit")
            .map(canonical_claude_model);
        match canonical_model {
            Some(model) => {
                if raw_has_model.as_deref() != Some(model.as_str()) {
                    needs_override = true;
                    has_workshop_setting = true;
                }
                def.insert("model".into(), Value::String(model));
            }
            None => {
                if raw_has_model
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|raw| !raw.is_empty() && raw != "inherit")
                {
                    needs_override = true;
                    has_workshop_setting = true;
                }
                def.remove("model");
            }
        }

        let resolved_effort = effective_effort(agent, &overlay).map(|e| {
            if e == "ultracode" {
                "xhigh".to_string()
            } else {
                e
            }
        });
        match resolved_effort {
            Some(effort) => {
                if raw_has_effort.as_deref() != Some(effort.as_str()) {
                    needs_override = true;
                    has_workshop_setting = true;
                }
                def.insert("effort".into(), Value::String(effort));
            }
            None => {
                def.remove("effort");
            }
        }

        match agent
            .memory
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            Some(memory) => {
                def.insert("memory".into(), Value::String(memory.to_string()));
            }
            None => {
                def.remove("memory");
            }
        }

        let helper_needs_bash_strip = helper_policy.network_off || helper_policy.confined;
        if helper_needs_bash_strip || !helper_policy.is_empty() {
            needs_override = true;
            has_workshop_setting = true;
        }
        if !helper_policy.is_empty() {
            def.remove("mcpServers");
        }

        if agent.tools_explicit || !agent.tools.is_empty() {
            let filtered_tools: Vec<String> = agent
                .tools
                .iter()
                .filter(|t| {
                    let base = t.split_once('(').map_or(t.as_str(), |(b, _)| b).trim();
                    if helper_needs_bash_strip && matches!(base, "Bash" | "PowerShell") {
                        return false;
                    }
                    if helper_policy.network_off && matches!(base, "WebFetch" | "WebSearch") {
                        return false;
                    }
                    if !helper_policy.is_empty()
                        && base.starts_with("mcp__")
                        && !base.starts_with("mcp__hyprlayer__")
                    {
                        return false;
                    }
                    true
                })
                .cloned()
                .collect();
            def.insert("tools".into(), json!(filtered_tools));
        } else {
            def.remove("tools");
        }

        if !agent.skills.is_empty() {
            def.insert("skills".into(), json!(agent.skills));
        } else {
            def.remove("skills");
        }

        let mut disallowed = agent.disallowed_tools.clone();
        if helper_needs_bash_strip {
            push_unique(&mut disallowed, "Bash".into());
            push_unique(&mut disallowed, "PowerShell".into());
        }
        if helper_policy.network_off {
            push_unique(&mut disallowed, "WebFetch".into());
            push_unique(&mut disallowed, "WebSearch".into());
        }
        let allowed_skills = if overlay.restrict_skills == Some(true) {
            needs_override = true;
            has_workshop_setting = true;
            if agent.skills.is_empty() {
                push_unique(&mut disallowed, "Skill".into());
            } else {
                let skills_list = available_skills.get_or_insert_with(|| {
                    skills::list_skills(Some(input.worktree), input.skill_home)
                        .into_iter()
                        .map(|s| s.name)
                        .collect()
                });
                for skill in skills_list.iter() {
                    if !agent.skills.iter().any(|allowed| allowed == skill)
                        && !skill.contains(['(', ')', ','])
                    {
                        push_unique(&mut disallowed, format!("Skill({skill})"));
                    }
                }
            }
            Some(agent.skills.clone())
        } else {
            None
        };

        let allowed_delegates = if !overlay.delegates.is_empty() {
            needs_override = true;
            has_workshop_setting = true;
            let mut allowed = Vec::new();
            let mut other_names = Vec::new();
            for peer in &valid_agents {
                let peer_name = claude_agent_name(peer);
                if peer.path == agent.path && peer_name == eff_name {
                    continue;
                }
                let peer_overlay =
                    resolve_overlay(&input.library.overlays, peer, Some(input.project_root));
                let peer_policy = ProtectionPolicy::from_overlay(&peer_overlay, false);
                let peer_blocked = (!peer.managed && peer_overlay.is_draft())
                    || (!helper_policy.is_empty()
                        && weaker_protection_reason(&peer_policy, &helper_policy).is_some());
                if !peer_blocked
                    && delegate_matches(peer, &peer_name, &overlay.delegates, input.project_root)
                {
                    push_unique(&mut allowed, peer_name.clone());
                    if peer.source == "plugin" && peer.modified && peer.name != peer_name {
                        push_unique(&mut allowed, peer.name.clone());
                    }
                } else {
                    push_unique(&mut other_names, peer_name.clone());
                    if peer.source == "plugin" && peer.modified && peer.name != peer_name {
                        push_unique(&mut other_names, peer.name.clone());
                    }
                }
            }
            for rule in agents::agent_deny_rules(&other_names) {
                push_unique(&mut disallowed, rule);
            }
            Some(allowed)
        } else {
            None
        };

        if !disallowed.is_empty() {
            def.insert("disallowedTools".into(), json!(disallowed));
        } else {
            def.remove("disallowedTools");
        }

        // WHY: Setting `permissionMode` in `--agents` can loosen a stricter live parent (e.g.
        // acceptEdits over a live default/dontAsk parent) and masks the parent's live mode in
        // PreToolUse payloads. Omit it so Claude inherits the parent's live mode, and enforce any
        // helper mode below Bypass through helper-guard against PreToolUse `permission_mode`.
        let eff_mode = effective_permission_mode(agent, &overlay);
        let guarded_mode = eff_mode.filter(|m| *m != PermissionMode::BypassPermissions);
        if overlay.permission_mode.is_some() {
            has_workshop_setting = true;
        }
        if guarded_mode.is_some()
            || raw_has_permission_mode
                .as_deref()
                .is_some_and(|raw| !raw.trim().is_empty())
        {
            needs_override = true;
        }
        def.remove("permissionMode");

        let has_prompt_vars = PROMPT_VAR_TOKENS.iter().any(|t| agent.prompt.contains(t));
        let mut prompt = if has_prompt_vars {
            needs_override = true;
            has_workshop_setting = true;
            expand_helper_prompt(&agent.prompt, input.prompt_vars)
        } else {
            agent.prompt.clone()
        };
        let context_start = if !overlay.context.is_empty() {
            let appendix = load_context_appendix(input.worktree, &overlay.context);
            if !appendix.is_empty() {
                needs_override = true;
                has_workshop_setting = true;
                let start = prompt.len();
                prompt.push_str(&appendix);
                Some(start)
            } else {
                None
            }
        } else {
            None
        };
        def.insert("prompt".into(), Value::String(prompt));

        if !needs_override {
            continue;
        }

        let safe_delegates = (guarded_mode.is_some() || !helper_policy.is_empty()).then(|| {
            let max_rank = guarded_mode.map(permission_mode_rank);
            let mut safe = Vec::new();
            for (peer_name, peer_mode, peer_policy) in &peer_meta {
                let mode_ok = max_rank
                    .is_none_or(|mr| peer_mode.is_some_and(|pm| permission_mode_rank(pm) <= mr));
                let prot_ok = helper_policy.is_empty()
                    || weaker_protection_reason(peer_policy, &helper_policy).is_none();
                if mode_ok && prot_ok {
                    push_unique(&mut safe, peer_name.clone());
                }
            }
            safe
        });
        let confined_roots = helper_policy.confined.then(|| {
            let mut roots = vec![input.worktree.to_path_buf()];
            roots.extend(input.thoughts_dirs.iter().cloned());
            roots
        });
        let helper_protected_writes = if helper_policy.confined {
            vec![
                input.worktree.join(".git"),
                input.worktree.join(".claude").join("settings.json"),
                input.worktree.join(".claude").join("settings.local.json"),
            ]
        } else {
            Vec::new()
        };
        let guard_policy = (guarded_mode.is_some()
            || allowed_delegates.is_some()
            || allowed_skills.is_some()
            || !helper_policy.is_empty())
        .then(|| HelperGuardPolicy {
            helper_name: eff_name.clone(),
            permission_mode: guarded_mode,
            parent_mode: input.parent_mode,
            allowed_delegates,
            allowed_skills,
            safe_delegates,
            deny_all: false,
            rules: helper_policy.rules.clone(),
            confined_write_roots: confined_roots.clone(),
            confined_read_roots: confined_roots,
            protected_write_paths: helper_protected_writes,
            protected_read_paths: Vec::new(),
            network_off: helper_policy.network_off,
            strict_mcp: !helper_policy.is_empty(),
            harness: Some(Harness::Claude),
        });

        let uses_extended_fields = guard_policy.is_some()
            || def.contains_key("effort")
            || def.contains_key("memory")
            || def.contains_key("skills")
            || def.contains_key("disallowedTools")
            || def.contains_key("permissionMode")
            || def.contains_key("hooks")
            || def.contains_key("mcpServers")
            || def.contains_key("maxTurns");

        if old_claude && uses_extended_fields {
            if !has_workshop_setting {
                continue;
            }
            deny_helper_names(agent, &eff_name, input, &mut denied_names, &mut out);
            out.warnings.push(format!(
                "Blocked helper '{eff_name}': installed Claude version is older than {}.{}.{} and would ignore helper settings.",
                CLAUDE_HELPER_FIELDS_MIN[0],
                CLAUDE_HELPER_FIELDS_MIN[1],
                CLAUDE_HELPER_FIELDS_MIN[2],
            ));
            continue;
        }

        if guard_policy.is_some() && input.ctl.is_none() {
            if !has_workshop_setting {
                continue;
            }
            deny_helper_names(agent, &eff_name, input, &mut denied_names, &mut out);
            out.warnings.push(format!(
                "Blocked helper '{eff_name}': helper guard hook binary is unavailable."
            ));
            continue;
        }

        out.entries.push(ResolvedHelper {
            name: eff_name.clone(),
            definition: def.clone(),
            guard_policy: guard_policy.clone(),
            context_start,
        });
        if agent.source == "plugin"
            && agent.modified
            && agent.name != eff_name
            && input.reserved_agent_name != Some(agent.name.as_str())
        {
            let bare_policy = guard_policy.map(|mut policy| {
                policy.helper_name = agent.name.clone();
                policy
            });
            out.entries.push(ResolvedHelper {
                name: agent.name.clone(),
                definition: def,
                guard_policy: bare_policy,
                context_start,
            });
        }
    }

    out
}

fn non_empty<'a>(val: &'a str, fallback: &'a str) -> &'a str {
    if val.trim().is_empty() { fallback } else { val }
}

pub fn expand_helper_prompt(template: &str, vars: &PromptVars) -> String {
    let table: [(&str, &str); 5] = [
        ("{{branch}}", non_empty(&vars.branch, "(no branch)")),
        (
            "{{base_branch}}",
            non_empty(&vars.base_branch, "(no base branch)"),
        ),
        (
            "{{changed_files}}",
            non_empty(&vars.changed_files, "(no changes)"),
        ),
        ("{{diff}}", non_empty(&vars.diff, "(no diff)")),
        (
            "{{last_commit}}",
            non_empty(&vars.last_commit, "(no commits yet)"),
        ),
    ];
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some((at, token, value)) = table
        .iter()
        .filter_map(|&(token, value)| rest.find(token).map(|at| (at, token, value)))
        .min_by_key(|&(at, ..)| at)
    {
        out.push_str(&rest[..at]);
        out.push_str(value);
        rest = &rest[at + token.len()..];
    }
    out.push_str(rest);
    out
}

pub fn load_context_appendix(worktree: &Path, paths: &[String]) -> String {
    let Ok(real_root) = std::fs::canonicalize(worktree) else {
        return String::new();
    };
    let mut out = String::new();
    let mut total_bytes = 0usize;

    for raw in paths {
        if total_bytes >= MAX_CONTEXT_TOTAL_BYTES {
            break;
        }
        let rel = raw.trim();
        if rel.is_empty() || !is_safe_relative(Path::new(rel)) {
            continue;
        }
        let candidate = worktree.join(rel);
        let Ok(real) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !real.starts_with(&real_root) {
            continue;
        }
        if real.is_dir() {
            append_context_dir(
                &real,
                &real_root,
                rel,
                &mut out,
                &mut total_bytes,
                MAX_CONTEXT_TOTAL_BYTES,
            );
        } else if real.is_file() {
            append_context_file(
                &real,
                rel,
                &mut out,
                &mut total_bytes,
                MAX_CONTEXT_TOTAL_BYTES,
            );
        }
    }

    out
}

fn is_safe_relative(path: &Path) -> bool {
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    has_normal
}

fn append_context_dir(
    dir: &Path,
    real_root: &Path,
    rel_prefix: &str,
    out: &mut String,
    total_bytes: &mut usize,
    budget: usize,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    files.sort();
    let prefix = rel_prefix.trim_end_matches('/');
    for file in files.into_iter().take(MAX_CONTEXT_DIR_FILES) {
        if *total_bytes >= budget {
            break;
        }
        let Ok(real) = std::fs::canonicalize(&file) else {
            continue;
        };
        if !real.starts_with(real_root) || !real.is_file() {
            continue;
        }
        let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let label = format!("{prefix}/{name}");
        append_context_file(&real, &label, out, total_bytes, budget);
    }
}

fn append_context_file(
    real: &Path,
    label: &str,
    out: &mut String,
    total_bytes: &mut usize,
    budget: usize,
) {
    let remaining = budget.saturating_sub(*total_bytes);
    if remaining == 0 {
        return;
    }
    let cap = remaining.min(MAX_CONTEXT_FILE_BYTES);
    let Ok(file) = std::fs::File::open(real) else {
        return;
    };
    let mut buf = Vec::new();
    if file.take((cap + 1) as u64).read_to_end(&mut buf).is_err() {
        return;
    }
    if buf.is_empty() || buf.contains(&0) {
        return;
    }
    let truncated = buf.len() > cap;
    if truncated {
        buf.truncate(cap);
    }
    let text = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(err) => {
            if !truncated {
                return;
            }
            let valid = err.utf8_error().valid_up_to();
            if valid == 0 {
                return;
            }
            String::from_utf8_lossy(&err.into_bytes()[..valid]).into_owned()
        }
    };
    out.push_str("\n\n---\n<!-- context: ");
    out.push_str(label);
    out.push_str(" -->\n");
    out.push_str(text.trim_end());
    if truncated {
        out.push_str("\n... (truncated)");
    }
    *total_bytes += text.len();
}

pub(crate) fn read_agent_file_safe(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_AGENT_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

pub(crate) fn delegate_matches(
    peer: &AgentFile,
    peer_name: &str,
    delegates: &[String],
    project_root: &Path,
) -> bool {
    let keys = overlay_lookup_keys(peer, Some(project_root));
    let peer_file = Path::new(&peer.path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    delegates.iter().any(|entry| {
        if entry == peer_name || keys.iter().any(|k| k == entry) {
            return true;
        }
        if peer.source == "plugin"
            && let Some(plugin) = peer.plugin.as_deref()
            && !peer_file.is_empty()
            && entry.contains(plugin)
            && Path::new(entry)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == peer_file)
        {
            return true;
        }
        false
    })
}

pub(crate) fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.iter().any(|existing| existing == &item) {
        list.push(item);
    }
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

pub fn evaluate_helper_guard(
    policy: &HelperGuardPolicy,
    tool_name: &str,
    tool_input: Option<&Value>,
) -> HelperGuardVerdict {
    evaluate_helper_guard_with_context(policy, tool_name, tool_input, None, Path::new("."))
}

pub fn evaluate_helper_guard_with_mode(
    policy: &HelperGuardPolicy,
    tool_name: &str,
    tool_input: Option<&Value>,
    live_mode: Option<PermissionMode>,
) -> HelperGuardVerdict {
    evaluate_helper_guard_with_context(policy, tool_name, tool_input, live_mode, Path::new("."))
}

pub fn evaluate_helper_guard_with_context(
    policy: &HelperGuardPolicy,
    tool_name: &str,
    tool_input: Option<&Value>,
    live_mode: Option<PermissionMode>,
    cwd: &Path,
) -> HelperGuardVerdict {
    if policy.deny_all {
        return HelperGuardVerdict::Deny(format!(
            "Helper '{}' is blocked by Hyprlayer and cannot run {}.",
            policy.helper_name, tool_name
        ));
    }

    if policy.network_off && matches!(tool_name, "WebFetch" | "WebSearch") {
        return HelperGuardVerdict::Deny(format!(
            "Agent '{}' has network access turned off and cannot run {}.",
            policy.helper_name, tool_name
        ));
    }
    if (policy.network_off || policy.strict_mcp)
        && tool_name.starts_with("mcp__")
        && !tool_name.starts_with("mcp__hyprlayer__")
    {
        return HelperGuardVerdict::Deny(format!(
            "Agent '{}' is protected and cannot call external MCP tool {}.",
            policy.helper_name, tool_name
        ));
    }

    let is_write_tool = matches!(tool_name, "Write" | "Edit" | "MultiEdit" | "NotebookEdit");
    if is_write_tool {
        let paths = tool_input.map(extract_file_paths).unwrap_or_default();
        if !policy.protected_write_paths.is_empty() {
            if paths.is_empty() {
                return HelperGuardVerdict::Deny(format!(
                    "Agent '{}' could not verify the target path for {}.",
                    policy.helper_name, tool_name
                ));
            }
            if paths
                .iter()
                .any(|p| path_within_roots(p, cwd, &policy.protected_write_paths))
            {
                return HelperGuardVerdict::Deny(format!(
                    "Agent '{}' cannot modify protected Claude or git configuration files.",
                    policy.helper_name
                ));
            }
        }
        if let Some(roots) = &policy.confined_write_roots {
            if paths.is_empty() {
                return HelperGuardVerdict::Deny(format!(
                    "Agent '{}' must stay in the worktree and could not verify the target path for {}.",
                    policy.helper_name, tool_name
                ));
            }
            if !paths.iter().all(|p| path_within_roots(p, cwd, roots)) {
                return HelperGuardVerdict::Deny(format!(
                    "Agent '{}' must stay in the worktree and cannot write outside it.",
                    policy.helper_name
                ));
            }
        }
    }

    if matches!(
        tool_name,
        "Read" | "Glob" | "Grep" | "read" | "glob" | "grep" | "find_by_name" | "grep_search"
    ) {
        let mut paths = tool_input.map(extract_file_paths).unwrap_or_default();
        if let Some(input) = tool_input {
            paths.extend(extract_glob_pattern_paths(tool_name, input, cwd));
        }
        if !policy.protected_read_paths.is_empty()
            && paths.iter().any(|p| {
                path_within_roots(p, cwd, &policy.protected_read_paths)
                    || search_root_contains_protected(p, cwd, &policy.protected_read_paths)
            })
        {
            return HelperGuardVerdict::Deny(format!(
                "Agent '{}' cannot read protected credential files.",
                policy.helper_name
            ));
        }
        if let Some(roots) = &policy.confined_read_roots
            && paths.iter().any(|p| !path_within_roots(p, cwd, roots))
        {
            return HelperGuardVerdict::Deny(format!(
                "Agent '{}' must stay in the worktree and cannot read outside it.",
                policy.helper_name
            ));
        }
    }

    if let Some(verdict) = evaluate_rules_for_harness(
        &policy.rules,
        tool_name,
        tool_input,
        cwd,
        live_mode,
        policy.harness,
    ) {
        match verdict {
            RuleVerdict::Deny(reason) => return HelperGuardVerdict::Deny(reason),
            RuleVerdict::Ask(reason) => {
                if policy.harness == Some(Harness::Codex) {
                    return HelperGuardVerdict::Deny(reason);
                }
                return HelperGuardVerdict::Ask(reason);
            }
            RuleVerdict::Allow => {}
        }
    }

    if tool_name == "Skill"
        && let Some(allowed) = &policy.allowed_skills
    {
        let raw_skill = tool_input
            .and_then(|input| input.get("skill").or_else(|| input.get("name")))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let norm_skill = raw_skill.trim_start_matches('/');
        if norm_skill.is_empty()
            || !allowed
                .iter()
                .any(|name| name == raw_skill || name.trim_start_matches('/') == norm_skill)
        {
            return HelperGuardVerdict::Deny(format!(
                "Helper '{}' is not allowed to invoke skill '{}'.",
                policy.helper_name,
                if raw_skill.is_empty() {
                    "(unnamed)"
                } else {
                    raw_skill
                }
            ));
        }
    }

    if matches!(tool_name, "Agent" | "Task") {
        let target = tool_input
            .and_then(|input| input.get("subagent_type"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if let Some(allowed) = &policy.allowed_delegates
            && (target.is_empty() || !allowed.iter().any(|name| name == target))
        {
            return HelperGuardVerdict::Deny(format!(
                "Helper '{}' is not allowed to delegate to '{}'.",
                policy.helper_name,
                if target.is_empty() {
                    "(unnamed)"
                } else {
                    target
                }
            ));
        }
        if let Some(safe) = &policy.safe_delegates
            && (!policy.rules.is_empty()
                || policy.network_off
                || policy.confined_write_roots.is_some())
            && (target.is_empty() || !safe.iter().any(|name| name == target))
        {
            return HelperGuardVerdict::Deny(format!(
                "Agent '{}' cannot delegate to '{}' because that agent has weaker protections.",
                policy.helper_name,
                if target.is_empty() {
                    "(unnamed)"
                } else {
                    target
                }
            ));
        }
    }

    let Some(helper_mode) = policy.permission_mode else {
        return HelperGuardVerdict::Allow;
    };
    let effective_live = live_mode.unwrap_or(PermissionMode::BypassPermissions);
    if permission_mode_rank(effective_live) <= permission_mode_rank(helper_mode) {
        return HelperGuardVerdict::Allow;
    }

    if matches!(tool_name, "Agent" | "Task") {
        let target = tool_input
            .and_then(|input| input.get("subagent_type"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let safe = policy
            .safe_delegates
            .as_deref()
            .is_some_and(|list| !target.is_empty() && list.iter().any(|name| name == target));
        if !safe {
            return HelperGuardVerdict::Deny(format!(
                "Helper '{}' runs in {} mode and cannot delegate to '{}'.",
                policy.helper_name,
                helper_mode.as_str(),
                if target.is_empty() {
                    "(unnamed)"
                } else {
                    target
                }
            ));
        }
        return HelperGuardVerdict::Allow;
    }

    let is_edit = matches!(tool_name, "Write" | "Edit" | "NotebookEdit");
    let is_shell = matches!(tool_name, "Bash" | "PowerShell");
    let is_mutating_mcp = tool_name.starts_with("mcp__") && !is_read_only_hyprlayer_mcp(tool_name);

    match helper_mode {
        PermissionMode::Plan if is_edit || is_shell || is_mutating_mcp => {
            HelperGuardVerdict::Deny(format!(
                "Helper '{}' runs in Plan mode and cannot run {}.",
                policy.helper_name, tool_name
            ))
        }
        PermissionMode::DontAsk if is_edit || is_shell || is_mutating_mcp => {
            HelperGuardVerdict::Deny(format!(
                "Helper '{}' runs in Don't ask mode and cannot run {} without an allow rule.",
                policy.helper_name, tool_name
            ))
        }
        PermissionMode::Default if is_edit || is_shell || is_mutating_mcp => {
            HelperGuardVerdict::Ask(format!(
                "Helper '{}' runs in Ask each time mode and requires approval for {}.",
                policy.helper_name, tool_name
            ))
        }
        PermissionMode::AcceptEdits if is_shell || is_mutating_mcp => {
            HelperGuardVerdict::Ask(format!(
                "Helper '{}' runs in Accept edits mode and requires approval for {}.",
                policy.helper_name, tool_name
            ))
        }
        PermissionMode::Auto if is_edit || is_shell || is_mutating_mcp => {
            HelperGuardVerdict::Ask(format!(
                "Helper '{}' runs in Auto mode and requires approval for {} under Bypass.",
                policy.helper_name, tool_name
            ))
        }
        _ => HelperGuardVerdict::Allow,
    }
}

fn extract_glob_pattern_paths(tool_name: &str, input: &Value, cwd: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let keys: &[&str] = match tool_name {
        "Glob" | "glob" | "find_by_name" => &["pattern", "Pattern", "glob"],
        "Grep" | "grep" | "grep_search" => &["glob"],
        _ => &[],
    };
    let base = input
        .get("path")
        .or_else(|| input.get("Path"))
        .or_else(|| input.get("SearchDirectory"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            let p = Path::new(raw);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                cwd.join(p)
            }
        })
        .unwrap_or_else(|| cwd.to_path_buf());
    for key in keys {
        let Some(raw) = input.get(*key).and_then(Value::as_str) else {
            continue;
        };
        let norm = raw.trim().replace('\\', "/");
        if norm.is_empty() {
            continue;
        }
        let static_prefix = norm
            .split(['*', '?', '[', '{'])
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        let is_windows_abs = norm.len() >= 3
            && norm.as_bytes()[0].is_ascii_alphabetic()
            && norm.as_bytes()[1] == b':'
            && norm.as_bytes()[2] == b'/';
        if norm.starts_with('/') || norm.starts_with("//") || is_windows_abs {
            let target = if static_prefix.is_empty() {
                if is_windows_abs { &norm[..3] } else { "/" }
            } else {
                static_prefix
            };
            out.push(target.to_string());
        } else if norm.starts_with("~/") || norm == "~" {
            let rest = norm.strip_prefix("~/").unwrap_or("");
            let rest_prefix = rest
                .split(['*', '?', '[', '{'])
                .next()
                .unwrap_or("")
                .trim_end_matches('/');
            let expanded = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .map(|home| {
                    if rest_prefix.is_empty() {
                        home
                    } else {
                        home.join(rest_prefix)
                    }
                })
                .unwrap_or_else(|| PathBuf::from("/"));
            out.push(expanded.to_string_lossy().into_owned());
        } else if norm.split('/').any(|seg| seg == "..") {
            let probe = if static_prefix.is_empty() {
                norm.as_str()
            } else {
                static_prefix
            };
            out.push(base.join(probe).to_string_lossy().into_owned());
        }
    }
    out
}

fn search_root_contains_protected(raw: &str, cwd: &Path, protected: &[PathBuf]) -> bool {
    let joined = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        cwd.join(raw)
    };
    let root = crate::agent_protections::resolve_path_strict(&joined);
    protected.iter().any(|p| {
        let target = crate::agent_protections::resolve_path_strict(p);
        target.starts_with(&root)
    })
}

fn is_read_only_hyprlayer_mcp(tool_name: &str) -> bool {
    let Some(rest) = tool_name.strip_prefix("mcp__hyprlayer__") else {
        return false;
    };
    READ_TOOLS.contains(&rest)
}
