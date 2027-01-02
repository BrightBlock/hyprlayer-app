//! `agents.ts` and `models.ts`' catalog: the agent library's rules, with no view state.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

use hyprlayer_core::agent_protections::{AgentLimit, ProtectionPolicy, WorkshopCapabilities};
use hyprlayer_core::agents::{
    AgentFile, AgentOverlay, AgentRule, AgentRuleAction, AgentStatus, canonical_claude_model,
    effective_effort, effective_permission_mode, overlay_key, overlay_lookup_keys,
    remove_overlay_keys, resolve_overlay,
};
use hyprlayer_core::chat_agent::{agent_has_agent_tool, agent_limit_block};
use hyprlayer_core::claude::ClaudeModel;
use hyprlayer_core::contract::rules::RuleTarget;
use hyprlayer_core::settings::AgentLibrarySettings;
use hyprlayer_core::skills::AgentSkill;
use hyprlayer_models::{Harness, PermissionMode};
use hyprlayer_proto::Features;
use regex::Regex;

/// The selection that opens a blank agent rather than a file.
pub const NEW_AGENT_PATH: &str = "new";
pub const INHERIT_MODEL: &str = "inherit";

/// `AgentTab`: the Agents section lists yours, the System section the plugin and managed ones.
pub use crate::workshop_state::AgentTab;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditorTab {
    #[default]
    Setup,
    Prompt,
    Capabilities,
    Permissions,
}

impl EditorTab {
    pub const ALL: [EditorTab; 4] = [
        Self::Setup,
        Self::Prompt,
        Self::Capabilities,
        Self::Permissions,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Prompt => "prompt",
            Self::Capabilities => "capabilities",
            Self::Permissions => "permissions",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Setup => "Setup",
            Self::Prompt => "Prompt",
            Self::Capabilities => "Capabilities",
            Self::Permissions => "Permissions",
        }
    }
}

/// An agent file with its library overlay: what the editor edits and Save writes.
#[derive(Clone, Debug, PartialEq)]
pub struct Working {
    pub agent: AgentFile,
    pub overlay: AgentOverlay,
}

/// The selected agent's edits over what it opened with; it exists once edited or new.
#[derive(Clone, Debug)]
pub struct Draft {
    pub base: Working,
    pub now: Working,
}

impl Draft {
    pub fn new(working: Working) -> Self {
        Self {
            base: working.clone(),
            now: working,
        }
    }
}

/// The editor's `dirty`: a changed file or overlay, a new file, or a changed default.
pub fn dirty(now: &Working, base: &Working, default_changed: bool) -> bool {
    now != base || is_unsaved(&now.agent) || default_changed
}

pub fn is_system(agent: &AgentFile) -> bool {
    agent.source == "plugin" || agent.managed
}

pub fn is_managed(agent: &AgentFile) -> bool {
    agent.managed
}

pub fn is_unsaved(agent: &AgentFile) -> bool {
    agent.path.is_empty()
}

pub fn is_all_projects(agent: &AgentFile) -> bool {
    agent.source != "project"
}

/// `visibleAgents`: a project scope shows only that project's own agents under Yours.
pub fn visible_agents<'a>(
    agents: &'a [AgentFile],
    tab: AgentTab,
    project_scope: bool,
    search: &str,
) -> Vec<&'a AgentFile> {
    let q = search.trim().to_lowercase();
    agents
        .iter()
        .filter(|a| is_system(a) == (tab == AgentTab::System))
        .filter(|a| !(tab == AgentTab::Yours && project_scope && a.source != "project"))
        .filter(|a| {
            q.is_empty()
                || a.name.to_lowercase().contains(&q)
                || a.description.to_lowercase().contains(&q)
        })
        .collect()
}

pub fn new_agent(source: &str) -> AgentFile {
    AgentFile {
        source: source.into(),
        ..AgentFile::default()
    }
}

/// Claude Code skips an agent file without a name or a description.
pub fn is_complete(agent: &AgentFile) -> bool {
    !agent.name.trim().is_empty() && !agent.description.trim().is_empty()
}

pub fn duplicate_agent(agent: &AgentFile, overlay: &AgentOverlay) -> AgentFile {
    AgentFile {
        path: String::new(),
        plugin: None,
        managed: false,
        source: if is_system(agent) {
            "user".into()
        } else {
            agent.source.clone()
        },
        name: format!("{} copy", agent.name),
        effort: effective_effort(agent, overlay),
        permission_mode: effective_permission_mode(agent, overlay),
        updated_at: None,
        fingerprint: None,
        parse_error: None,
        field_warnings: Default::default(),
        shipped_path: None,
        modified: false,
        ..agent.clone()
    }
}

pub fn overlay_for_agent(
    library: &AgentLibrarySettings,
    agent: &AgentFile,
    project: Option<&str>,
) -> AgentOverlay {
    resolve_overlay(&library.overlays, agent, project.map(Path::new))
}

pub fn is_default_agent(
    library: &AgentLibrarySettings,
    agent: &AgentFile,
    project: Option<&str>,
) -> bool {
    let Some(default) = library.default_agent.as_deref() else {
        return false;
    };
    overlay_lookup_keys(agent, project.map(Path::new))
        .iter()
        .any(|key| key == default)
}

pub fn working_from_stored(agent: &AgentFile, overlay: AgentOverlay) -> Working {
    let mut resolved = agent.clone();
    resolved.effort = effective_effort(agent, &overlay);
    resolved.permission_mode = effective_permission_mode(agent, &overlay);
    Working {
        agent: resolved,
        overlay,
    }
}

pub fn is_draft(agent: &AgentFile, overlay: &AgentOverlay) -> bool {
    !is_system(agent) && overlay.status == Some(AgentStatus::Draft)
}

pub fn protection_issue(
    agent: &AgentFile,
    overlay: &AgentOverlay,
    server_os: &str,
    protections_supported: bool,
) -> Option<String> {
    if is_managed(agent) {
        return None;
    }
    let has_agent_tool =
        agent_has_agent_tool(&agent.tools, agent.tools_explicit, &agent.disallowed_tools);
    let policy = ProtectionPolicy::from_overlay(overlay, false);
    let caps = WorkshopCapabilities::from_overlay(overlay, has_agent_tool);
    if policy.is_empty() && caps.is_empty() {
        return None;
    }
    if !policy.is_empty() && !protections_supported {
        return Some("This server doesn't support agent protections yet.".into());
    }
    let harness = effective_harness(overlay);
    agent_limit_block(
        &agent.name,
        overlay,
        has_agent_tool,
        harness,
        effective_permission_mode(agent, overlay),
        false,
        server_os,
    )
    .map(|(detail, _)| detail)
}

use crate::format::plural;

const DESCRIPTION_MAX: usize = 90;

static SENTENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^.*?[.!?](\s|$)").expect("a sentence pattern"));
static TRAILING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[,;:.\s]+$").expect("a trailing pattern"));

/// `shortDescription`: the first sentence, cut at a word under 90 characters.
pub fn short_description(description: &str) -> String {
    let flat = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = SENTENCE
        .captures(&flat)
        .map(|c| {
            let whole = c.get(0).map_or("", |m| m.as_str());
            whole[..whole.len() - c.get(1).map_or(0, |m| m.len())].to_string()
        })
        .unwrap_or(flat);
    if text.chars().count() <= DESCRIPTION_MAX {
        return text;
    }
    let cut: String = text.chars().take(DESCRIPTION_MAX).collect();
    let kept = match cut.rfind(' ') {
        Some(space) if cut[..space].chars().count() > DESCRIPTION_MAX / 2 => &cut[..space],
        _ => cut.as_str(),
    };
    format!("{}…", TRAILING.replace(kept, ""))
}

pub struct MemoryScope {
    pub key: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
}

pub const MEMORY_SCOPES: [MemoryScope; 3] = [
    MemoryScope {
        key: "local",
        label: "Local",
        hint: "Kept in .claude/agent-memory-local/<name>/ (not committed)",
    },
    MemoryScope {
        key: "project",
        label: "Project",
        hint: "Kept in this repo's .claude/agent-memory/<name>/",
    },
    MemoryScope {
        key: "user",
        label: "Everywhere",
        hint: "Follows the agent across every project",
    },
];

pub fn has_unknown_memory_scope(memory: Option<&str>) -> bool {
    memory.is_some_and(|m| !m.is_empty() && !MEMORY_SCOPES.iter().any(|s| s.key == m))
}

pub const AGENT_TOOLS: [(&str, &str); 9] = [
    ("Read", "Read files in the worktree"),
    ("Write", "Create new files"),
    ("Edit", "Modify existing files"),
    ("Bash", "Run shell commands"),
    ("WebFetch", "Fetch a URL"),
    ("WebSearch", "Search the web"),
    ("Task", "Delegate to a sub-agent"),
    ("NotebookEdit", "Edit Jupyter notebooks"),
    ("Skill", "Invoke a skill"),
];

const READ_ONLY_TOOLS: [&str; 1] = ["Read"];

fn known_tool(key: &str) -> bool {
    AGENT_TOOLS.iter().any(|(k, _)| *k == key)
}

pub fn inherits_all_tools(agent: &AgentFile) -> bool {
    !agent.tools_explicit && agent.tools.is_empty()
}

pub fn tool_enabled(agent: &AgentFile, key: &str) -> bool {
    inherits_all_tools(agent) || agent.tools.iter().any(|t| t == key)
}

fn pinned_tools(agent: &AgentFile) -> Vec<String> {
    if inherits_all_tools(agent) {
        AGENT_TOOLS.iter().map(|(k, _)| k.to_string()).collect()
    } else {
        agent.tools.clone()
    }
}

/// Off drops every `item`; on appends it unless already there.
fn toggled(list: Vec<String>, item: &str, on: bool) -> Vec<String> {
    match (on, list.iter().any(|t| t == item)) {
        (true, false) => list.into_iter().chain([item.to_string()]).collect(),
        (false, true) => list.into_iter().filter(|t| t != item).collect(),
        _ => list,
    }
}

pub fn set_tool(agent: &AgentFile, key: &str, on: bool) -> (Vec<String>, bool) {
    (toggled(pinned_tools(agent), key, on), true)
}

pub fn enable_all_tools() -> (Vec<String>, bool) {
    (Vec::new(), false)
}

pub fn read_only_tools(agent: &AgentFile) -> (Vec<String>, bool) {
    let list = READ_ONLY_TOOLS
        .iter()
        .map(|t| t.to_string())
        .chain(agent.tools.iter().filter(|t| !known_tool(t)).cloned())
        .collect();
    (list, true)
}

pub fn tool_summary(agent: &AgentFile) -> String {
    if inherits_all_tools(agent) {
        return "Inherits every tool from the session that spawns it. Turn one off to pin an explicit list".into();
    }
    if agent.tools.is_empty() {
        return format!(
            "0 of {} enabled · no tools available to the model",
            AGENT_TOOLS.len()
        );
    }
    let known = agent.tools.iter().filter(|t| known_tool(t)).count();
    format!(
        "{known} of {} enabled · disabled tools are hidden from the model entirely",
        AGENT_TOOLS.len()
    )
}

pub fn tool_summary_for(agent: &AgentFile, harness: Harness) -> String {
    use hyprlayer_core::agent::{ToolEnforcement, limit_support};

    let enforcement = limit_support(harness, AgentLimit::Tools).tool_enforcement();
    let name = harness.display_name();
    if inherits_all_tools(agent) {
        return match enforcement {
            ToolEnforcement::ByPermission => format!(
                "Inherits every tool from the session. Turn one off to restrict by permission on {name}"
            ),
            ToolEnforcement::AtCallTime => format!(
                "Inherits every tool from the session. Turn one off to refuse at call time on {name}"
            ),
            ToolEnforcement::Hidden => tool_summary(agent),
        };
    }
    if agent.tools.is_empty() {
        return match enforcement {
            ToolEnforcement::ByPermission => format!(
                "0 of {} enabled · enforced by permission on {name}",
                AGENT_TOOLS.len()
            ),
            ToolEnforcement::AtCallTime => format!(
                "0 of {} enabled · refused at call time on {name}",
                AGENT_TOOLS.len()
            ),
            ToolEnforcement::Hidden => tool_summary(agent),
        };
    }
    let known = agent.tools.iter().filter(|t| known_tool(t)).count();
    match enforcement {
        ToolEnforcement::ByPermission => format!(
            "{known} of {} enabled · disabled tools are enforced by permission on {name}",
            AGENT_TOOLS.len()
        ),
        ToolEnforcement::AtCallTime => format!(
            "{known} of {} enabled · disabled tools are refused at call time on {name}",
            AGENT_TOOLS.len()
        ),
        ToolEnforcement::Hidden => tool_summary(agent),
    }
}

pub fn extra_tools(tools: &[String]) -> Vec<String> {
    tools
        .iter()
        .filter(|t| !t.starts_with("mcp__") && !known_tool(t))
        .cloned()
        .collect()
}

fn mcp_prefix(server: &str) -> String {
    format!("mcp__{server}__")
}

pub fn mcp_enabled(agent: &AgentFile, server: &str) -> bool {
    let prefix = mcp_prefix(server);
    agent.tools.iter().any(|t| t.starts_with(&prefix))
}

pub fn mcp_tools(agent: &AgentFile, server: &str) -> Vec<String> {
    let prefix = mcp_prefix(server);
    agent
        .tools
        .iter()
        .filter(|t| t.starts_with(&prefix))
        .cloned()
        .collect()
}

pub fn set_mcp(agent: &AgentFile, server: &str, on: bool) -> (Vec<String>, bool) {
    let prefix = mcp_prefix(server);
    let wildcard = on.then(|| format!("{prefix}*"));
    let list = pinned_tools(agent)
        .into_iter()
        .filter(|t| !t.starts_with(&prefix))
        .chain(wildcard)
        .collect();
    (list, true)
}

pub fn skill_enabled(agent: &AgentFile, name: &str) -> bool {
    agent.skills.iter().any(|s| s == name)
}

pub fn set_skill(agent: &AgentFile, name: &str, on: bool) -> (Vec<String>, Vec<String>, bool) {
    let skills = toggled(agent.skills.clone(), name, on);
    let (tools, tools_explicit) = if on && !inherits_all_tools(agent) {
        set_tool(agent, "Skill", true)
    } else {
        (agent.tools.clone(), agent.tools_explicit)
    };
    (skills, tools, tools_explicit)
}

pub fn extra_skills(skills: &[String], known: &[AgentSkill]) -> Vec<String> {
    skills
        .iter()
        .filter(|s| !known.iter().any(|k| &k.name == *s))
        .cloned()
        .collect()
}

pub fn skill_tokens_k(chars: u32) -> String {
    format!("{:.1}", chars as f64 / 3.8 / 1000.0)
}

pub fn skill_summary(agent: &AgentFile, known: &[AgentSkill]) -> String {
    let enabled: Vec<&AgentSkill> = known
        .iter()
        .filter(|k| agent.skills.contains(&k.name))
        .collect();
    let chars: u32 = enabled.iter().map(|k| k.chars).sum();
    format!(
        "{} of {} preloaded · ~{}k tokens added per spawn",
        enabled.len(),
        known.len(),
        skill_tokens_k(chars)
    )
}

pub fn skills_restricted(overlay: &AgentOverlay) -> bool {
    overlay.restrict_skills == Some(true)
        || overlay
            .rules
            .iter()
            .any(|r| r.action == AgentRuleAction::Deny && r.pattern == "Skill")
}

static SKILL_RULE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Skill(\([^)]*\))?$").expect("a skill rule pattern"));

fn next_rule_number(rules: &[AgentRule]) -> u64 {
    rules
        .iter()
        .map(|r| r.id.get(1..).and_then(|n| n.parse().ok()).unwrap_or(0))
        .max()
        .unwrap_or(0)
        + 1
}

pub fn set_skills_restricted(overlay: &mut AgentOverlay, restrict: bool) {
    overlay.rules.retain(|r| !SKILL_RULE.is_match(&r.pattern));
    overlay.restrict_skills = restrict.then_some(true);
}

pub fn new_rule(existing: &[AgentRule]) -> AgentRule {
    let next = next_rule_number(existing);
    AgentRule {
        id: format!("r{next}"),
        action: AgentRuleAction::Ask,
        pattern: "Bash(:*)".into(),
    }
}

pub fn prompt_stats(prompt: &str) -> String {
    let len = prompt.encode_utf16().count();
    let tokens = ((len as f64 / 3.8).round() as usize).max(1);
    format!("{len} chars · ~{tokens} tokens")
}

/// `SDLC_PHASES`, with each phase's stage colour (`PHASE_COLOR`); "Any stage" has none.
pub const SDLC_PHASES: [&str; 6] = [
    "Discover", "Design", "Build", "Verify", "Deliver", ANY_STAGE,
];
pub const ANY_STAGE: &str = "Any stage";

const STAGE_PHASE: [(&str, &str); 8] = [
    ("general", ANY_STAGE),
    ("research", "Discover"),
    ("plan", "Design"),
    ("implement", "Build"),
    ("validate", "Verify"),
    ("commit", "Deliver"),
    ("ship", "Deliver"),
    ("revise", "Verify"),
];

const AGENT_PHASE: [(&str, &str); 11] = [
    ("adversarial-reviewer", "Verify"),
    ("ship", "Deliver"),
    ("archivist", "Discover"),
    ("codebase-analyzer", "Discover"),
    ("codebase-locator", "Discover"),
    ("codebase-pattern-finder", "Discover"),
    ("jira-searcher", "Discover"),
    ("jira-ticket-reader", "Discover"),
    ("thoughts-analyzer", "Discover"),
    ("thoughts-locator", "Discover"),
    ("web-search-researcher", "Discover"),
];

static STAGE_PHRASE: LazyLock<Regex> = LazyLock::new(|| {
    let keys: Vec<&str> = STAGE_PHASE.iter().map(|(k, _)| *k).collect();
    Regex::new(&format!(
        r"(?i)\b(?:during|in)\s+the\s+({})\s+stage\b",
        keys.join("|")
    ))
    .expect("a stage phrase pattern")
});

/// `phaseFolder`: the stage the description names, else the bundle's known agents, else Any stage.
pub fn phase_folder(agent: &AgentFile) -> String {
    let phase_in = |table: &[(&str, &'static str)], key: &str| {
        table
            .iter()
            .find(|(k, _)| *k == key)
            .map_or(ANY_STAGE, |(_, p)| *p)
    };
    STAGE_PHRASE
        .captures(&agent.description)
        .and_then(|c| c.get(1))
        .map(|stage| phase_in(&STAGE_PHASE, &stage.as_str().to_lowercase()))
        .unwrap_or_else(|| phase_in(&AGENT_PHASE, &agent.name))
        .to_string()
}

pub fn stages_for_phase(folder: &str) -> Vec<&'static str> {
    STAGE_PHASE
        .iter()
        .filter(|(_, p)| *p == folder)
        .map(|(k, _)| *k)
        .collect()
}

pub fn folder_of(agent: &AgentFile, overlay: &AgentOverlay, group_uncategorized: bool) -> String {
    let overlay_folder = overlay.folder.clone().filter(|f| !f.is_empty());
    if is_system(agent) {
        overlay_folder
            .or_else(|| agent.plugin.clone())
            .unwrap_or_default()
    } else {
        agent
            .category
            .clone()
            .filter(|c| !c.is_empty())
            .or(overlay_folder)
            .or_else(|| group_uncategorized.then(|| phase_folder(agent)))
            .unwrap_or_default()
    }
}

pub fn system_folder_of(
    agent: &AgentFile,
    library: &AgentLibrarySettings,
    project: Option<&str>,
) -> String {
    overlay_for_agent(library, agent, project)
        .folder
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| phase_folder(agent))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folders {
    Yours { group_uncategorized: bool },
    System,
}

impl Folders {
    pub fn of(
        self,
        agent: &AgentFile,
        library: &AgentLibrarySettings,
        project: Option<&str>,
    ) -> String {
        match self {
            Self::Yours {
                group_uncategorized,
            } => folder_of(
                agent,
                &overlay_for_agent(library, agent, project),
                group_uncategorized,
            ),
            Self::System => system_folder_of(agent, library, project),
        }
    }
}

pub fn folder_list(
    agents: &[&AgentFile],
    library: &AgentLibrarySettings,
    project: Option<&str>,
    folders: Folders,
) -> Vec<String> {
    let named: BTreeSet<String> = agents
        .iter()
        .map(|a| folders.of(a, library, project))
        .filter(|f| !f.is_empty())
        .chain(library.folders.iter().cloned())
        .collect();
    let rank = |f: &str| {
        SDLC_PHASES
            .iter()
            .position(|p| *p == f)
            .unwrap_or(SDLC_PHASES.len())
    };
    let mut sorted: Vec<String> = named.into_iter().collect();
    sorted.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| locale_cmp(a, b)));
    sorted
}

fn locale_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| b.cmp(a))
}

pub fn agent_meta(agent: &AgentFile, overlay: &AgentOverlay, catalog: &[ModelOption]) -> String {
    if agent.parse_error.is_some() {
        return "Invalid agent file".into();
    }
    let tools = if inherits_all_tools(agent) {
        "all tools".to_string()
    } else {
        plural(agent.tools.len(), "tool")
    };
    format!(
        "{} · {tools} · {}",
        effective_model_label(agent, overlay, catalog),
        plural(agent.skills.len(), "skill")
    )
}

/// One line of the agent list: a folder header or an agent, `indented` under its folder.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentRow<'a> {
    Group {
        folder: String,
        count: usize,
        open: bool,
    },
    Agent {
        agent: &'a AgentFile,
        indented: bool,
    },
}

/// `agentRows`: loose agents first, then each folder in `folders` order with its members.
pub fn agent_rows<'a>(
    agents: &[&'a AgentFile],
    folders: &[String],
    closed: &BTreeSet<String>,
    folder_of: impl Fn(&AgentFile) -> String,
    keep_empty: &BTreeSet<String>,
) -> Vec<AgentRow<'a>> {
    let (loose, filed): (Vec<_>, Vec<_>) = agents
        .iter()
        .map(|a| (folder_of(a), *a))
        .partition(|(f, _)| f.is_empty());
    // A loose agent never joins a group, even one named "".
    let members_of = |folder: &str| -> Vec<&'a AgentFile> {
        filed
            .iter()
            .filter(|(f, _)| f == folder)
            .map(|(_, a)| *a)
            .collect()
    };
    let loose = loose.into_iter().map(|(_, agent)| AgentRow::Agent {
        agent,
        indented: false,
    });
    let grouped = folders
        .iter()
        .map(|folder| (folder, members_of(folder)))
        .filter(|(folder, members)| !members.is_empty() || keep_empty.contains(*folder))
        .flat_map(|(folder, members)| {
            let open = !closed.contains(folder);
            let header = AgentRow::Group {
                folder: folder.clone(),
                count: members.len(),
                open,
            };
            let shown = if open { members } else { Vec::new() };
            std::iter::once(header).chain(shown.into_iter().map(|agent| AgentRow::Agent {
                agent,
                indented: true,
            }))
        });
    loose.chain(grouped).collect()
}

/// A Claude model the editor offers (`ModelOption`).
#[derive(Clone, Debug, PartialEq)]
pub struct ModelOption {
    pub key: String,
    pub label: String,
    pub hint: Option<String>,
    pub flag: Option<String>,
    pub description: Option<String>,
    pub disabled: bool,
}

fn preset(key: &str, label: &str, hint: Option<&str>, flag: Option<&str>) -> ModelOption {
    ModelOption {
        key: key.into(),
        label: label.into(),
        hint: hint.map(Into::into),
        flag: flag.map(Into::into),
        description: None,
        disabled: false,
    }
}

const DEFAULT_MODEL_KEY: &str = "opus";

fn fallback_models() -> Vec<ModelOption> {
    vec![
        preset("opus", "Opus 5", Some("1M"), None),
        preset("sonnet", "Sonnet 5", None, Some("sonnet")),
        preset("sonnet-1m", "Sonnet 5", Some("1M"), Some("sonnet[1m]")),
        preset("haiku", "Haiku 4.5", None, Some("haiku")),
        preset("fable", "Fable 5", Some("1M"), Some("fable")),
    ]
}

fn legacy_models() -> Vec<ModelOption> {
    vec![
        preset("sonnet-4-6", "Sonnet 4.6", None, Some("claude-sonnet-4-6")),
        preset(
            "sonnet-4-6-1m",
            "Sonnet 4.6",
            Some("1M"),
            Some("claude-sonnet-4-6[1m]"),
        ),
        preset("opus-4-8", "Opus 4.8", None, Some("claude-opus-4-8")),
        preset(
            "opus-4-8-1m",
            "Opus 4.8",
            Some("1M"),
            Some("claude-opus-4-8[1m]"),
        ),
        preset("opus-4-7", "Opus 4.7", None, Some("claude-opus-4-7")),
        preset(
            "opus-4-7-1m",
            "Opus 4.7",
            Some("1M"),
            Some("claude-opus-4-7[1m]"),
        ),
        preset("opus-4-6", "Opus 4.6", None, Some("claude-opus-4-6")),
        preset(
            "opus-4-6-1m",
            "Opus 4.6",
            Some("1M"),
            Some("claude-opus-4-6[1m]"),
        ),
        preset("opus-4-1", "Opus 4.1", None, Some("claude-opus-4-1")),
    ]
}

/// `MODELS`.
fn all_models() -> Vec<ModelOption> {
    fallback_models()
        .into_iter()
        .chain(legacy_models())
        .collect()
}

static RESOLVED_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[[^\]]*\]$").expect("a context suffix pattern"));
static RESOLVED_DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-\d{8}(-v\d+)?$").expect("a date suffix pattern"));

/// `modelDisplayName`: `claude-opus-4-8-20260101[1m]` reads "Opus 4.8".
pub fn model_display_name(resolved: Option<&str>) -> Option<String> {
    let resolved = resolved.filter(|r| !r.is_empty())?;
    let bare = RESOLVED_SUFFIX.replace(resolved, "");
    let bare = bare.trim_prefix("claude-");
    let bare = RESOLVED_DATE.replace(bare, "");
    let mut parts = bare.split('-');
    let family = parts.next().filter(|f| !f.is_empty())?;
    let version: Vec<&str> = parts.collect();
    if !family.chars().all(|c| c.is_ascii_lowercase())
        || !version
            .iter()
            .all(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let name = family[..1].to_uppercase() + &family[1..];
    Some(if version.is_empty() {
        name
    } else {
        format!("{name} {}", version.join("."))
    })
}

fn one_million(ids: &[Option<&str>]) -> bool {
    ids.iter().flatten().any(|id| id.contains("[1m]"))
}

/// Gives each keyless model, in order, its first candidate that no model holds yet.
fn claim_keys<I: IntoIterator<Item = String>>(
    live: &[ClaudeModel],
    mut keys: Vec<Option<String>>,
    candidates: impl Fn(&ClaudeModel) -> I,
) -> Vec<Option<String>> {
    for (i, m) in live.iter().enumerate() {
        if keys[i].is_none() {
            keys[i] = candidates(m)
                .into_iter()
                .find(|c| !keys.iter().flatten().any(|k| k == c));
        }
    }
    keys
}

fn live_model_options(live: &[ClaudeModel]) -> Vec<ModelOption> {
    let models = all_models();
    let preferred = |m: &ClaudeModel| match &m.flag {
        None => Some(DEFAULT_MODEL_KEY.to_string()),
        Some(flag) => models
            .iter()
            .find(|s| s.flag.as_ref() == Some(flag))
            .map(|s| s.key.clone()),
    };
    let fallback = |m: &ClaudeModel| {
        let million = one_million(&[m.flag.as_deref(), m.resolved_model.as_deref()]);
        let by_name = model_display_name(m.resolved_model.as_deref()).and_then(|name| {
            models
                .iter()
                .find(|s| {
                    s.flag.is_some()
                        && s.label == name
                        && (s.hint.as_deref() == Some("1M")) == million
                })
                .map(|s| s.key.clone())
        });
        [by_name, m.flag.clone(), m.resolved_model.clone()]
            .into_iter()
            .flatten()
            .filter(|c| !c.is_empty())
    };
    let keys = claim_keys(live, vec![None; live.len()], preferred);
    let keys = claim_keys(live, keys, fallback);
    live.iter()
        .zip(keys)
        .filter_map(|(m, key)| {
            let key = key?;
            let million = one_million(&[m.flag.as_deref(), m.resolved_model.as_deref()]);
            let default = m.flag.is_none();
            let name = model_display_name(m.resolved_model.as_deref())
                .unwrap_or_else(|| strip_disabled(&m.display_name));
            let hint = [
                default.then(|| name.clone()),
                million.then(|| "1M".to_string()),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            Some(ModelOption {
                key,
                label: if default { "Default".into() } else { name },
                hint: (!hint.is_empty()).then_some(hint),
                flag: m.flag.clone(),
                description: m.description.clone(),
                disabled: m.disabled,
            })
        })
        .collect()
}

fn strip_disabled(name: &str) -> String {
    let trimmed = name.trim_end();
    let lower = trimmed.to_lowercase();
    match lower.strip_suffix("(disabled)") {
        Some(rest) => trimmed[..rest.len()].trim_end().to_string(),
        None => name.to_string(),
    }
}

/// `claudeModels`: the probe's models when it listed any, else the fallback, then legacy ones.
pub fn claude_models(live: Option<&[ClaudeModel]>) -> Vec<ModelOption> {
    let current = match live.filter(|l| !l.is_empty()) {
        Some(live) => live_model_options(live),
        None => fallback_models(),
    };
    let legacy: Vec<ModelOption> = legacy_models()
        .into_iter()
        .filter(|m| {
            !current.iter().any(|c| c.flag == m.flag) && !current.iter().any(|c| c.key == m.key)
        })
        .collect();
    current.into_iter().chain(legacy).collect()
}

pub fn claude_file_model_value(option: &ModelOption) -> String {
    option
        .flag
        .clone()
        .unwrap_or_else(|| canonical_claude_model(&option.key))
}

pub fn claude_model_matches(stored: Option<&str>, option: &ModelOption) -> bool {
    let Some(stored) = stored.filter(|m| !m.is_empty() && *m != INHERIT_MODEL) else {
        return false;
    };
    let file_value = claude_file_model_value(option);
    stored == option.key
        || option.flag.as_deref() == Some(stored)
        || canonical_claude_model(stored) == file_value
}

pub fn custom_claude_model(stored: Option<&str>, catalog: &[ModelOption]) -> Option<String> {
    let stored = stored.filter(|m| !m.is_empty() && *m != INHERIT_MODEL)?;
    (!catalog
        .iter()
        .any(|option| claude_model_matches(Some(stored), option)))
    .then(|| stored.to_string())
}

pub fn effective_harness(overlay: &AgentOverlay) -> Harness {
    overlay.harness.unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelStorage {
    File,
    Overlay(Harness),
}

fn model_storage(overlay: &AgentOverlay) -> ModelStorage {
    match effective_harness(overlay) {
        Harness::Claude => ModelStorage::File,
        other => ModelStorage::Overlay(other),
    }
}

pub fn stored_model<'a>(agent: &'a AgentFile, overlay: &'a AgentOverlay) -> Option<&'a str> {
    match model_storage(overlay) {
        ModelStorage::File => agent.model.as_deref(),
        ModelStorage::Overlay(harness) => overlay.harness_model(harness),
    }
}

pub fn set_stored_model(working: &mut Working, value: Option<String>) {
    match model_storage(&working.overlay) {
        ModelStorage::File => working.agent.model = value,
        ModelStorage::Overlay(harness) => working.overlay.set_harness_model(harness, value),
    }
}

pub fn model_field_warning<'a>(
    agent: &'a AgentFile,
    overlay: &'a AgentOverlay,
) -> Option<&'a String> {
    match model_storage(overlay) {
        ModelStorage::File if agent.model.is_none() => agent.field_warnings.get("model"),
        ModelStorage::File | ModelStorage::Overlay(_) => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentModelOption {
    pub id: String,
    pub label: String,
    pub hint: Option<String>,
    pub checked: bool,
    pub disabled: bool,
    pub value: String,
    pub truncate: bool,
}

pub fn model_radio_options(
    agent: &AgentFile,
    overlay: &AgentOverlay,
    catalog: &[ModelOption],
    harness_choices: &[String],
) -> (bool, Vec<AgentModelOption>) {
    match model_storage(overlay) {
        ModelStorage::File => {
            let inherit = agent
                .model
                .as_deref()
                .is_none_or(|m| m.is_empty() || m == INHERIT_MODEL);
            let rows = catalog.iter().map(|m| AgentModelOption {
                id: format!("agent-model:{}", m.key),
                label: m.label.clone(),
                hint: if m.disabled {
                    Some(
                        m.description
                            .clone()
                            .unwrap_or_else(|| "unavailable".into()),
                    )
                } else {
                    m.hint.clone()
                },
                checked: claude_model_matches(agent.model.as_deref(), m),
                disabled: m.disabled,
                value: claude_file_model_value(m),
                truncate: false,
            });
            let custom =
                custom_claude_model(agent.model.as_deref(), catalog).map(|id| AgentModelOption {
                    id: format!("agent-model:custom:{id}"),
                    label: id.clone(),
                    hint: Some("From file".into()),
                    checked: true,
                    disabled: false,
                    value: id,
                    truncate: true,
                });
            (inherit, rows.chain(custom).collect())
        }
        ModelStorage::Overlay(harness) => {
            let selected = overlay.harness_model(harness).map(str::to_string);
            let missing_selected = selected
                .iter()
                .filter(|current| !harness_choices.iter().any(|c| c == *current))
                .cloned();
            let options = harness_choices
                .iter()
                .cloned()
                .chain(missing_selected)
                .map(|id| AgentModelOption {
                    checked: selected.as_deref() == Some(id.as_str()),
                    id: format!("agent-model:{id}"),
                    label: id.clone(),
                    hint: None,
                    disabled: false,
                    value: id,
                    truncate: false,
                })
                .collect();
            (selected.is_none(), options)
        }
    }
}

pub fn available_harnesses(features: &Features) -> Vec<Harness> {
    [
        Harness::Claude,
        Harness::Codex,
        Harness::Opencode,
        Harness::Antigravity,
    ]
    .into_iter()
    .filter(|h| features.supports_harness(h.as_str()))
    .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HarnessCaps {
    pub tools: Option<&'static str>,
    pub mcp: Option<&'static str>,
    pub skills_preload: Option<&'static str>,
    pub skills_restrict: Option<&'static str>,
    pub delegates: Option<&'static str>,
    pub memory: Option<&'static str>,
    pub auto_mode: Option<&'static str>,
    pub network: Option<&'static str>,
    pub outside_worktree: Option<&'static str>,
    pub rules_command_only: bool,
}

pub fn harness_caps(harness: Harness) -> HarnessCaps {
    let cap = |limit| hyprlayer_core::agent::limit_support(harness, limit).ui_label();
    let tool_rule = RuleTarget::Tool {
        name: "Read".into(),
        arg: None,
    };
    let rules_command_only = !hyprlayer_core::agent::limit_support(
        harness,
        AgentLimit::Rule {
            target: &tool_rule,
            action: AgentRuleAction::Deny,
        },
    )
    .is_supported();
    HarnessCaps {
        tools: cap(AgentLimit::Tools),
        mcp: cap(AgentLimit::Mcp),
        skills_preload: cap(AgentLimit::SkillsPreload),
        skills_restrict: cap(AgentLimit::RestrictSkills),
        delegates: cap(AgentLimit::Delegates),
        memory: cap(AgentLimit::Memory),
        auto_mode: cap(AgentLimit::AutoMode),
        network: cap(AgentLimit::NetworkOff { is_windows: false }),
        outside_worktree: cap(AgentLimit::OutsideWorktree {
            is_windows: false,
            network_off: true,
        }),
        rules_command_only,
    }
}

pub fn model_label(model: Option<&str>, catalog: &[ModelOption]) -> String {
    let Some(model) = model.filter(|m| !m.is_empty() && *m != INHERIT_MODEL) else {
        return "Inherit".into();
    };
    let models = all_models();
    match catalog
        .iter()
        .find(|m| claude_model_matches(Some(model), m))
        .or_else(|| models.iter().find(|m| claude_model_matches(Some(model), m)))
    {
        Some(option) => match &option.hint {
            Some(hint) => format!("{} ({hint})", option.label),
            None => option.label.clone(),
        },
        None => model.to_string(),
    }
}

pub fn effective_model_label(
    agent: &AgentFile,
    overlay: &AgentOverlay,
    catalog: &[ModelOption],
) -> String {
    match model_storage(overlay) {
        ModelStorage::File => model_label(agent.model.as_deref(), catalog),
        ModelStorage::Overlay(harness) => overlay
            .harness_model(harness)
            .map(str::to_string)
            .unwrap_or_else(|| "Inherit".into()),
    }
}

pub const EFFORTS: [(&str, &str); 6] = [
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
    ("max", "Max"),
    ("ultracode", "Ultracode"),
];

pub const PERMISSION_MODES: [(PermissionMode, &str, &str); 6] = [
    (
        PermissionMode::Default,
        "Ask each time",
        "Every tool call outside the allow rules waits for approval.",
    ),
    (
        PermissionMode::AcceptEdits,
        "Accept edits",
        "File edits apply straight away; commands still ask.",
    ),
    (
        PermissionMode::Plan,
        "Plan only",
        "Reads and reasons, but never writes files or runs commands.",
    ),
    (
        PermissionMode::Auto,
        "Auto",
        "A safety check approves safe actions and blocks risky ones. Nothing waits for your approval.",
    ),
    (
        PermissionMode::DontAsk,
        "Don't ask",
        "Only actions your allow rules cover can run. Anything else is refused without asking you.",
    ),
    (
        PermissionMode::BypassPermissions,
        "Bypass permissions",
        "No prompts at all. Worktree-only, for throwaway runs.",
    ),
];

/// `PROMPT_VARS`: the tokens a prompt can insert, with what each expands to.
pub const PROMPT_VARS: [(&str, &str); 5] = [
    ("{{branch}}", "Current worktree branch"),
    ("{{base_branch}}", "PR target branch"),
    ("{{changed_files}}", "Working-tree change summary"),
    ("{{diff}}", "Working-tree diff vs HEAD (truncated)"),
    ("{{last_commit}}", "Most recent commit subject"),
];

/// Insert variable: appended after a space unless the prompt is empty or ends a line.
pub fn insert_var(prompt: &str, token: &str) -> String {
    let gap = if !prompt.is_empty() && !prompt.ends_with('\n') {
        " "
    } else {
        ""
    };
    format!("{prompt}{gap}{token}")
}

/// `FolderCombo`'s suggestions: none once the value names exactly one folder.
pub fn folder_suggestions(value: &str, folders: &[String]) -> Vec<String> {
    let q = value.trim().to_lowercase();
    let matches: Vec<String> = folders
        .iter()
        .filter(|f| f.to_lowercase().contains(&q))
        .cloned()
        .collect();
    if matches.len() == 1 && matches[0].to_lowercase() == q {
        Vec::new()
    } else {
        matches
    }
}

pub fn saved_library(
    library: &mut AgentLibrarySettings,
    from: &AgentFile,
    to: &AgentFile,
    project: Option<&str>,
    mut overlay: AgentOverlay,
    is_default: bool,
) {
    let root = project.map(Path::new);
    overlay.effort = None;
    overlay.permission_mode = None;
    let from_keys = overlay_lookup_keys(from, root);
    let to_keys = overlay_lookup_keys(to, root);
    remove_overlay_keys(&mut library.overlays, from, root);
    remove_overlay_keys(&mut library.overlays, to, root);
    let to_key = overlay_key(to, root);
    if !overlay.is_empty() && !to_key.is_empty() {
        library.overlays.insert(to_key.clone(), overlay);
    }
    let was_default = library
        .default_agent
        .as_deref()
        .is_some_and(|d| from_keys.iter().any(|k| k == d) || to_keys.iter().any(|k| k == d));
    library.default_agent = if is_default && !to_key.is_empty() {
        Some(to_key)
    } else if was_default {
        None
    } else {
        library.default_agent.clone()
    };
}

pub fn removed_library(
    library: &mut AgentLibrarySettings,
    removed: &[AgentFile],
    project: Option<&str>,
) {
    let root = project.map(Path::new);
    for agent in removed {
        remove_overlay_keys(&mut library.overlays, agent, root);
        if !agent.modified && is_default_agent(library, agent, project) {
            library.default_agent = None;
        }
    }
}
