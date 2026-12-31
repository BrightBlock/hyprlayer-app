use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::path::{Path, PathBuf};

use hyprlayer_models::{Harness, PermissionMode};
use same_file::Handle;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use crate::docs::frontmatter::{
    FmPatch, FmValue, bom_len, extract_block, first_eol, loose_recover_mapping, patch_frontmatter,
};
use crate::docs::parts::match_eol;
use crate::error::{CoreError, Result};
use crate::hyprcli::AiPlatformStatus;

pub const MAX_AGENT_BYTES: u64 = 1024 * 1024;

const KEY_NAME: &str = "name";
const KEY_DESCRIPTION: &str = "description";
const KEY_TOOLS: &str = "tools";
const KEY_DISALLOWED_TOOLS: &str = "disallowedTools";
const KEY_MODEL: &str = "model";
const KEY_COLOR: &str = "color";
const KEY_MEMORY: &str = "memory";
const KEY_SKILLS: &str = "skills";
const KEY_CATEGORY: &str = "category";
const KEY_EFFORT: &str = "effort";
const KEY_PERMISSION_MODE: &str = "permissionMode";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentFile {
    pub path: String,
    pub source: String,
    pub plugin: Option<String>,
    pub managed: bool,
    pub name: String,
    pub description: String,
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tools_explicit: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disallowed_tools: Vec<String>,
    pub skills: Vec<String>,
    pub model: Option<String>,
    pub color: Option<String>,
    pub memory: Option<String>,
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_permission_mode"
    )]
    pub permission_mode: Option<PermissionMode>,
    pub prompt: String,
    pub updated_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub field_warnings: BTreeMap<String, String>,
    pub shipped_path: Option<String>,
    pub modified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessCounts {
    pub platform_id: String,
    pub agents: u32,
    pub skills: u32,
}

pub fn harness_counts(platforms: &[AiPlatformStatus], home: &Path) -> Vec<HarnessCounts> {
    platforms
        .iter()
        .filter_map(|p| {
            let root = crate::repos::expand_user_path(p.location.as_deref()?, Some(home)).ok()?;
            let ext = if p.id == "codex" { "toml" } else { "md" };
            Some(HarnessCounts {
                platform_id: p.id.clone(),
                agents: count_files(&root.join("agents"), ext),
                skills: crate::skills::skill_count(&root.join("skills")),
            })
        })
        .collect()
}

fn count_files(dir: &Path, ext: &str) -> u32 {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| {
                    let path = e.path();
                    path.is_file() && path.extension().is_some_and(|x| x == ext)
                })
                .count() as u32
        })
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentStatus {
    #[default]
    Published,
    Draft,
}

impl AgentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Draft => "draft",
        }
    }

    pub fn try_parse(s: &str) -> Option<Self> {
        match s {
            "published" => Some(Self::Published),
            "draft" => Some(Self::Draft),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentRuleAction {
    Allow,
    #[default]
    Ask,
    Deny,
}

impl AgentRuleAction {
    pub const ALL: [Self; 3] = [Self::Allow, Self::Ask, Self::Deny];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    pub fn try_parse(s: &str) -> Option<Self> {
        match s {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

// WHY: tolerant deserializers keep one unknown or legacy empty value from failing the entire settings.json load.
fn deserialize_rule_action<'de, D>(
    deserializer: D,
) -> std::result::Result<AgentRuleAction, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(raw
        .as_str()
        .and_then(AgentRuleAction::try_parse)
        .unwrap_or_default())
}

fn deserialize_opt_nonempty_string<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(raw
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string))
}

fn deserialize_opt_harness<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Harness>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(match raw.as_str() {
        Some("claude") => Some(Harness::Claude),
        Some("codex") => Some(Harness::Codex),
        Some("opencode") => Some(Harness::Opencode),
        Some("antigravity" | "agy") => Some(Harness::Antigravity),
        _ => None,
    })
}

fn deserialize_opt_status<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<AgentStatus>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(raw.as_str().and_then(AgentStatus::try_parse))
}

fn deserialize_opt_permission_mode<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<PermissionMode>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(raw.as_str().and_then(PermissionMode::try_parse))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRule {
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_rule_action")]
    pub action: AgentRuleAction,
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCollaborator {
    pub name: String,
    pub email: String,
    pub role: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentOverlay {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_nonempty_string"
    )]
    pub effort: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_harness"
    )]
    pub harness: Option<Harness>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_nonempty_string"
    )]
    pub folder: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_status"
    )]
    pub status: Option<AgentStatus>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_permission_mode"
    )]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<AgentRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_worktree: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delegates: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_nonempty_string"
    )]
    pub visibility: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collaborators: Vec<AgentCollaborator>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restrict_skills: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub harness_models: BTreeMap<String, String>,
}

impl AgentOverlay {
    pub fn is_empty(&self) -> bool {
        self.effort.is_none()
            && self.harness.is_none()
            && self.folder.is_none()
            && self.status.is_none()
            && self.permission_mode.is_none()
            && self.rules.is_empty()
            && self.network.is_none()
            && self.outside_worktree.is_none()
            && self.context.is_empty()
            && self.delegates.is_empty()
            && self.visibility.is_none()
            && self.collaborators.is_empty()
            && self.restrict_skills.is_none()
            && self.harness_models.is_empty()
    }

    pub fn is_draft(&self) -> bool {
        self.status == Some(AgentStatus::Draft)
    }

    pub fn strip_legacy_defaults(&mut self) {
        self.strip_legacy_defaults_keeping(None);
    }

    pub fn strip_legacy_defaults_keeping(&mut self, stored: Option<&AgentOverlay>) {
        if self.effort.as_deref() == Some("high")
            && stored.and_then(|s| s.effort.as_deref()) != Some("high")
        {
            self.effort = None;
        }
        if self.harness == Some(Harness::Claude)
            && stored.and_then(|s| s.harness) != Some(Harness::Claude)
        {
            self.harness = None;
        }
        if self.folder.as_deref().is_some_and(str::is_empty) {
            self.folder = None;
        }
        if self.status == Some(AgentStatus::Published)
            && stored.and_then(|s| s.status) != Some(AgentStatus::Published)
        {
            self.status = None;
        }
        if self.permission_mode == Some(PermissionMode::Default)
            && stored.and_then(|s| s.permission_mode) != Some(PermissionMode::Default)
        {
            self.permission_mode = None;
        }
        if self.network == Some(true) && stored.and_then(|s| s.network) != Some(true) {
            self.network = None;
        }
        if self.outside_worktree == Some(false)
            && stored.and_then(|s| s.outside_worktree) != Some(false)
        {
            self.outside_worktree = None;
        }
        if self.visibility.as_deref() == Some("private")
            && stored.and_then(|s| s.visibility.as_deref()) != Some("private")
        {
            self.visibility = None;
        }
        if let Some(prev) = stored {
            if self.restrict_skills.is_none() {
                self.restrict_skills = prev.restrict_skills;
            }
            if self.harness_models.is_empty() && !prev.harness_models.is_empty() {
                self.harness_models = prev.harness_models.clone();
            }
        }
    }

    pub fn harness_model(&self, harness: Harness) -> Option<&str> {
        self.harness_models
            .get(harness.as_str())
            .map(String::as_str)
            .filter(|m| !m.is_empty())
    }

    pub fn set_harness_model(&mut self, harness: Harness, model: Option<String>) {
        match model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
        {
            Some(m) => {
                self.harness_models.insert(harness.as_str().into(), m);
            }
            None => {
                self.harness_models.remove(harness.as_str());
            }
        }
    }
}

pub fn overlay_key(agent: &AgentFile, project_root: Option<&Path>) -> String {
    if agent.source == "plugin"
        && let Some(plugin) = agent.plugin.as_deref().filter(|p| !p.is_empty())
    {
        return format!("plugin:{plugin}/{}", agent.name);
    }
    if agent.source == "project"
        && let Some(root) = project_root
    {
        let path = Path::new(&agent.path);
        let rel = path
            .strip_prefix(root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| format!(".claude/agents/{n}"))
            });
        if let Some(rel) = rel {
            return format!("project:{}::{rel}", root.to_string_lossy());
        }
    }
    agent.path.clone()
}

pub fn overlay_lookup_keys(agent: &AgentFile, project_root: Option<&Path>) -> Vec<String> {
    let mut keys = Vec::new();
    let mut push = |key: String| {
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    };
    push(overlay_key(agent, project_root));
    push(agent.path.clone());
    if agent.source == "project"
        && let Some(root) = project_root
        && let Some(name) = Path::new(&agent.path).file_name()
    {
        push(
            root.join(".claude")
                .join("agents")
                .join(name)
                .to_string_lossy()
                .into_owned(),
        );
    }
    if let Some(shipped) = &agent.shipped_path {
        push(shipped.clone());
    }
    keys
}

pub fn claude_agent_name(agent: &AgentFile) -> String {
    if agent.source == "plugin"
        && let Some(plugin) = agent.plugin.as_deref().filter(|p| !p.is_empty())
    {
        format!("{plugin}:{}", agent.name)
    } else {
        agent.name.clone()
    }
}

pub fn has_unimplemented_protections(overlay: &AgentOverlay) -> bool {
    !overlay.rules.is_empty()
        || overlay.network == Some(false)
        || overlay.outside_worktree == Some(false)
}

pub fn permission_mode_rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::Plan => 0,
        PermissionMode::DontAsk => 1,
        PermissionMode::Default => 2,
        PermissionMode::AcceptEdits => 3,
        PermissionMode::Auto => 4,
        PermissionMode::BypassPermissions => 5,
    }
}

pub fn resolve_overlay(
    overlays: &HashMap<String, AgentOverlay>,
    agent: &AgentFile,
    project_root: Option<&Path>,
) -> AgentOverlay {
    overlay_lookup_keys(agent, project_root)
        .into_iter()
        .find_map(|key| overlays.get(&key).cloned())
        .unwrap_or_default()
}

pub fn remove_overlay_keys(
    overlays: &mut HashMap<String, AgentOverlay>,
    agent: &AgentFile,
    project_root: Option<&Path>,
) {
    for key in overlay_lookup_keys(agent, project_root) {
        overlays.remove(&key);
    }
}

pub fn canonical_claude_model(raw: &str) -> String {
    match raw.trim() {
        "sonnet-1m" => "sonnet[1m]".into(),
        "sonnet-4-6" => "claude-sonnet-4-6".into(),
        "sonnet-4-6-1m" => "claude-sonnet-4-6[1m]".into(),
        "opus-4-8" => "claude-opus-4-8".into(),
        "opus-4-8-1m" => "claude-opus-4-8[1m]".into(),
        "opus-4-7" => "claude-opus-4-7".into(),
        "opus-4-7-1m" => "claude-opus-4-7[1m]".into(),
        "opus-4-6" => "claude-opus-4-6".into(),
        "opus-4-6-1m" => "claude-opus-4-6[1m]".into(),
        "opus-4-1" => "claude-opus-4-1".into(),
        other => other.to_string(),
    }
}

pub fn effective_effort(agent: &AgentFile, overlay: &AgentOverlay) -> Option<String> {
    agent
        .effort
        .as_deref()
        .or(overlay.effort.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn effective_permission_mode(
    agent: &AgentFile,
    overlay: &AgentOverlay,
) -> Option<PermissionMode> {
    let mode = agent.permission_mode.or(overlay.permission_mode)?;
    if mode == PermissionMode::BypassPermissions && agent.source != "user" {
        return None;
    }
    Some(mode)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentContextFile {
    pub path: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMcpServer {
    pub name: String,
    pub scope: String,
    pub transport: String,
}

pub(crate) fn agents_dir(claude_root: &Path) -> PathBuf {
    claude_root.join("agents")
}

fn roots(worktree: Option<&Path>, home: Option<&Path>) -> Vec<(PathBuf, &'static str)> {
    let mut out = Vec::new();
    if let Some(wt) = worktree {
        out.push((agents_dir(&wt.join(".claude")), "project"));
    }
    if let Some(home) = home {
        out.push((agents_dir(&home.join(".claude")), "user"));
    }
    out
}

pub fn agents_dir_for(
    worktree: Option<&Path>,
    home: Option<&Path>,
    source: &str,
) -> Option<PathBuf> {
    roots(worktree, home)
        .into_iter()
        .find(|(_, s)| *s == source)
        .map(|(dir, _)| dir)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn yaml_get<'a>(map: &'a serde_yaml::Mapping, key: &str) -> Option<&'a serde_yaml::Value> {
    map.get(serde_yaml::Value::String(key.into()))
}

fn format_yaml_value(value: &serde_yaml::Value) -> String {
    let raw = match value {
        serde_yaml::Value::Null => "null".into(),
        serde_yaml::Value::Bool(b) => b.to_string(),
        serde_yaml::Value::Number(n) => n.to_string(),
        serde_yaml::Value::String(s) => s.trim().to_string(),
        serde_yaml::Value::Sequence(seq) => {
            let items: Vec<String> = seq.iter().map(format_yaml_value).collect();
            format!("[{}]", items.join(", "))
        }
        serde_yaml::Value::Mapping(_) => "{...}".into(),
        serde_yaml::Value::Tagged(t) => format_yaml_value(&t.value),
    };
    let single = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.chars().count() > 64 {
        let head: String = single.chars().take(61).collect();
        format!("{head}...")
    } else {
        single
    }
}

fn known_effort(value: &str) -> bool {
    matches!(
        value,
        "low" | "medium" | "high" | "xhigh" | "max" | "ultracode"
    )
}

fn yaml_text_field(
    map: &serde_yaml::Mapping,
    key: &str,
    warnings: &mut BTreeMap<String, String>,
) -> Option<String> {
    match yaml_get(map, key) {
        None | Some(serde_yaml::Value::Null) => None,
        Some(serde_yaml::Value::String(s)) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        Some(other) => {
            let shown = format_yaml_value(other);
            warnings.insert(
                key.into(),
                format!(
                    "File sets {key} to {shown}. Shown as not set and kept unless you change it."
                ),
            );
            None
        }
    }
}

fn yaml_list_field(
    map: &serde_yaml::Mapping,
    key: &str,
    warnings: &mut BTreeMap<String, String>,
) -> (Vec<String>, bool) {
    match yaml_get(map, key) {
        None | Some(serde_yaml::Value::Null) => (Vec::new(), false),
        Some(serde_yaml::Value::String(s)) => (split_scalar(s), true),
        Some(serde_yaml::Value::Sequence(seq)) => {
            let mut out = Vec::new();
            let mut bad = Vec::new();
            for item in seq {
                match item {
                    serde_yaml::Value::String(s) => out.extend(split_scalar(s)),
                    other => bad.push(format_yaml_value(other)),
                }
            }
            if !bad.is_empty() {
                warnings.insert(
                    key.into(),
                    format!(
                        "File has non-text {key} entry {}. Kept unless you change {key}.",
                        bad.join(", ")
                    ),
                );
            }
            (out, true)
        }
        Some(other) => {
            let shown = format_yaml_value(other);
            warnings.insert(
                key.into(),
                format!(
                    "File sets {key} to {shown}. Shown as not set and kept unless you change it."
                ),
            );
            (Vec::new(), false)
        }
    }
}

fn yaml_effort_field(
    map: &serde_yaml::Mapping,
    warnings: &mut BTreeMap<String, String>,
) -> Option<String> {
    match yaml_get(map, KEY_EFFORT) {
        None | Some(serde_yaml::Value::Null) => None,
        Some(serde_yaml::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else if known_effort(trimmed) {
                Some(trimmed.to_string())
            } else {
                warnings.insert(
                    KEY_EFFORT.into(),
                    format!(
                        "File sets effort to {trimmed}. Shown as not set and kept unless you pick one."
                    ),
                );
                None
            }
        }
        Some(serde_yaml::Value::Number(n)) => {
            warnings.insert(
                KEY_EFFORT.into(),
                format!("File sets effort to {n}. Shown as not set and kept unless you pick one."),
            );
            None
        }
        Some(other) => {
            let shown = format_yaml_value(other);
            warnings.insert(
                KEY_EFFORT.into(),
                format!(
                    "File sets effort to {shown}. Shown as not set and kept unless you pick one."
                ),
            );
            None
        }
    }
}

fn yaml_permission_mode_field(
    map: &serde_yaml::Mapping,
    source: &str,
    warnings: &mut BTreeMap<String, String>,
) -> Option<PermissionMode> {
    match yaml_get(map, KEY_PERMISSION_MODE) {
        None | Some(serde_yaml::Value::Null) => None,
        Some(serde_yaml::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            match PermissionMode::try_parse(trimmed) {
                Some(PermissionMode::BypassPermissions) if source != "user" => None,
                Some(mode) => Some(mode),
                None => {
                    warnings.insert(
                        KEY_PERMISSION_MODE.into(),
                        format!(
                            "File sets permissionMode to {trimmed}. Ignored and kept unless you pick one."
                        ),
                    );
                    None
                }
            }
        }
        Some(other) => {
            let shown = format_yaml_value(other);
            warnings.insert(
                KEY_PERMISSION_MODE.into(),
                format!(
                    "File sets permissionMode to {shown}. Ignored and kept unless you pick one."
                ),
            );
            None
        }
    }
}

fn unclosed_frontmatter(text: &str) -> bool {
    let rest = &text[bom_len(text)..];
    rest.starts_with("---\n") || rest.starts_with("---\r\n") || rest == "---"
}

fn error_agent(path: &Path, source: &str, detail: String, text: Option<&str>) -> AgentFile {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();
    AgentFile {
        path: path.to_string_lossy().into_owned(),
        source: source.to_string(),
        name: stem,
        updated_at: mtime_ms(path),
        fingerprint: text.map(|t| sha256_hex(t.as_bytes())),
        parse_error: Some(detail),
        ..AgentFile::default()
    }
}

struct ParsedFrontmatter {
    map: Option<serde_yaml::Mapping>,
    body_offset: usize,
    was_strict_yaml: bool,
}

fn parse_frontmatter_map(text: &str) -> std::result::Result<ParsedFrontmatter, String> {
    match extract_block(text) {
        Some((block, body_offset)) => match serde_yaml::from_str::<serde_yaml::Value>(block) {
            Ok(serde_yaml::Value::Mapping(map)) => Ok(ParsedFrontmatter {
                map: Some(map),
                body_offset,
                was_strict_yaml: true,
            }),
            Ok(serde_yaml::Value::Null) => Ok(ParsedFrontmatter {
                map: None,
                body_offset,
                was_strict_yaml: true,
            }),
            Ok(_) => Err("Frontmatter must be a YAML mapping.".into()),
            Err(e) => match loose_recover_mapping(block) {
                Some(map) => Ok(ParsedFrontmatter {
                    map: Some(map),
                    body_offset,
                    was_strict_yaml: false,
                }),
                None => {
                    let msg = e.to_string();
                    let clean = msg.trim_end_matches('.');
                    Err(format!("Frontmatter could not be parsed as YAML: {clean}."))
                }
            },
        },
        None => {
            if unclosed_frontmatter(text) {
                return Err("Frontmatter is missing its closing ---.".into());
            }
            Ok(ParsedFrontmatter {
                map: None,
                body_offset: bom_len(text),
                was_strict_yaml: false,
            })
        }
    }
}

pub(crate) fn parse_frontmatter_json(
    text: &str,
) -> std::result::Result<serde_json::Map<String, serde_json::Value>, String> {
    let parsed = parse_frontmatter_map(text)?;
    let Some(map) = parsed.map else {
        return Ok(serde_json::Map::new());
    };
    let mut out = serde_json::Map::new();
    for (k, v) in map {
        let Some(key) = yaml_key_string(&k) else {
            continue;
        };
        if let Some(json_val) = yaml_to_json(&v) {
            out.insert(key, json_val);
        }
    }
    Ok(out)
}

fn yaml_key_string(key: &serde_yaml::Value) -> Option<String> {
    match key {
        serde_yaml::Value::String(s) => Some(s.clone()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        serde_yaml::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn yaml_to_json(value: &serde_yaml::Value) -> Option<serde_json::Value> {
    match value {
        serde_yaml::Value::Null => Some(serde_json::Value::Null),
        serde_yaml::Value::Bool(b) => Some(serde_json::Value::Bool(*b)),
        serde_yaml::Value::Number(n) => serde_json::to_value(n).ok(),
        serde_yaml::Value::String(s) => Some(serde_json::Value::String(s.clone())),
        serde_yaml::Value::Sequence(seq) => Some(serde_json::Value::Array(
            seq.iter().filter_map(yaml_to_json).collect(),
        )),
        serde_yaml::Value::Mapping(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if let (Some(key), Some(val)) = (yaml_key_string(k), yaml_to_json(v)) {
                    out.insert(key, val);
                }
            }
            Some(serde_json::Value::Object(out))
        }
        serde_yaml::Value::Tagged(tagged) => yaml_to_json(&tagged.value),
    }
}

fn yaml_text_missing(map: &serde_yaml::Mapping, key: &str) -> bool {
    match yaml_get(map, key) {
        None | Some(serde_yaml::Value::Null) => true,
        Some(serde_yaml::Value::String(s)) => s.trim().is_empty(),
        Some(_) => false,
    }
}

pub fn parse_agent(path: &Path, source: &str, text: &str) -> AgentFile {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();
    let fingerprint = Some(sha256_hex(text.as_bytes()));
    let ParsedFrontmatter {
        map, body_offset, ..
    } = match parse_frontmatter_map(text) {
        Ok(parsed) => parsed,
        Err(detail) => return error_agent(path, source, detail, Some(text)),
    };

    let empty = serde_yaml::Mapping::new();
    let map = map.as_ref().unwrap_or(&empty);
    let mut field_warnings = BTreeMap::new();
    let name = yaml_text_field(map, KEY_NAME, &mut field_warnings).unwrap_or(stem);
    let description =
        yaml_text_field(map, KEY_DESCRIPTION, &mut field_warnings).unwrap_or_default();
    let (tools, tools_explicit) = yaml_list_field(map, KEY_TOOLS, &mut field_warnings);
    let (disallowed_tools, _) = yaml_list_field(map, KEY_DISALLOWED_TOOLS, &mut field_warnings);
    let (skills, _) = yaml_list_field(map, KEY_SKILLS, &mut field_warnings);
    let model = yaml_text_field(map, KEY_MODEL, &mut field_warnings);
    let color = yaml_text_field(map, KEY_COLOR, &mut field_warnings);
    let memory = yaml_text_field(map, KEY_MEMORY, &mut field_warnings);
    let category = yaml_text_field(map, KEY_CATEGORY, &mut field_warnings);
    let effort = yaml_effort_field(map, &mut field_warnings);
    let permission_mode = yaml_permission_mode_field(map, source, &mut field_warnings);

    AgentFile {
        path: path.to_string_lossy().into_owned(),
        source: source.to_string(),
        plugin: None,
        managed: false,
        name,
        description,
        tools,
        tools_explicit,
        disallowed_tools,
        skills,
        model,
        color,
        memory,
        category,
        effort,
        permission_mode,
        prompt: text[body_offset..]
            .trim_start_matches(['\r', '\n'])
            .to_string(),
        updated_at: mtime_ms(path),
        fingerprint,
        parse_error: None,
        field_warnings,
        shipped_path: None,
        modified: false,
    }
}

fn split_scalar(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut push = |current: &mut String| {
        let entry = current.trim();
        if !entry.is_empty() {
            out.push(entry.to_string());
        }
        current.clear();
    };
    for ch in raw.chars() {
        match ch {
            '(' => {
                depth += 1;
                current.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(ch);
            }
            c if depth == 0 && (c == ',' || c.is_whitespace()) => push(&mut current),
            _ => current.push(ch),
        }
    }
    push(&mut current);
    out
}

fn mtime_ms(path: &Path) -> Option<f64> {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as f64)
}

fn collect_with_store_root(
    dir: &Path,
    source: &str,
    plugin: Option<&str>,
    store_root: Option<&Path>,
    out: &mut Vec<AgentFile>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let mut agent = match std::fs::metadata(&path) {
            Ok(meta) if !meta.is_file() => continue,
            Ok(meta) if meta.len() > MAX_AGENT_BYTES => {
                error_agent(&path, source, "File is larger than 1 MiB.".into(), None)
            }
            Ok(_) => match std::fs::read_to_string(&path) {
                Ok(text) => parse_agent(&path, source, &text),
                Err(e) => error_agent(
                    &path,
                    source,
                    format!(
                        "Couldn't read file: {}.",
                        e.to_string().trim_end_matches('.')
                    ),
                    None,
                ),
            },
            Err(e) => error_agent(
                &path,
                source,
                format!(
                    "Couldn't read file: {}.",
                    e.to_string().trim_end_matches('.')
                ),
                None,
            ),
        };
        agent.plugin = plugin.map(|p| p.to_string());
        agent.managed = store_root.is_some_and(|root| link_targets_store(&path, root));
        out.push(agent);
    }
}

fn collect_plugin_agents(out: &mut Vec<AgentFile>, home: Option<&Path>, store_root: Option<&Path>) {
    let Some(home) = home else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(home.join(".claude/plugins/installed_plugins.json"))
    else {
        return;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let Some(plugins) = json.get("plugins").and_then(|p| p.as_object()) else {
        return;
    };
    for (key, entries) in plugins {
        let label = key.split('@').next().unwrap_or(key);
        let Some(installs) = entries.as_array() else {
            continue;
        };
        for install in installs {
            let Some(path) = install.get("installPath").and_then(|p| p.as_str()) else {
                continue;
            };
            collect_with_store_root(
                &Path::new(path).join("agents"),
                "plugin",
                Some(label),
                store_root,
                out,
            );
        }
    }
}

pub(crate) fn peek_frontmatter_name(path: &Path) -> Option<String> {
    use std::io::Read as _;

    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(8192).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    let first = lines.next()?.trim_start_matches('\u{feff}').trim();
    if first != "---" {
        return None;
    }
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            break;
        }
        if let Some(rest) = line.trim_start().strip_prefix("name:") {
            let val = rest.trim().trim_matches(|c| c == '"' || c == '\'').trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

pub(crate) fn list_claude_agents(
    worktree: Option<&Path>,
    home: Option<&Path>,
    store_root: Option<&Path>,
) -> Vec<AgentFile> {
    let mut local: Vec<AgentFile> = Vec::new();
    for (dir, source) in roots(worktree, home) {
        let mut found = Vec::new();
        collect_with_store_root(&dir, source, None, store_root, &mut found);
        for agent in found {
            if !local.iter().any(|a| a.name == agent.name) {
                local.push(agent);
            }
        }
    }

    let mut plugins = Vec::new();
    collect_plugin_agents(&mut plugins, home, store_root);

    let mut out = local;
    let mut seen_plugins: std::collections::HashSet<String> = std::collections::HashSet::new();
    for mut shipped in plugins {
        let id = claude_agent_name(&shipped);
        if seen_plugins.insert(id) {
            shipped.shipped_path = Some(shipped.path.clone());
            out.push(shipped);
        }
    }
    out.sort_by_key(|a| claude_agent_name(a).to_lowercase());
    out
}

pub fn list_agents(
    worktree: Option<&Path>,
    home: Option<&Path>,
    store_root: Option<&Path>,
) -> Vec<AgentFile> {
    let mut owned: Vec<AgentFile> = Vec::new();
    for (dir, source) in roots(worktree, home) {
        let mut found = Vec::new();
        collect_with_store_root(&dir, source, None, store_root, &mut found);
        for agent in found {
            if !owned.iter().any(|a| a.name == agent.name) {
                owned.push(agent);
            }
        }
    }

    let mut plugins = Vec::new();
    collect_plugin_agents(&mut plugins, home, store_root);

    let mut out: Vec<AgentFile> = Vec::new();
    for mut shipped in plugins {
        if out
            .iter()
            .any(|a| a.name == shipped.name && a.plugin == shipped.plugin)
        {
            continue;
        }
        match owned.iter().position(|a| a.name == shipped.name) {
            Some(i) => {
                let override_file = owned.remove(i);
                out.push(AgentFile {
                    shipped_path: Some(shipped.path),
                    modified: true,
                    source: "plugin".into(),
                    plugin: shipped.plugin,
                    ..override_file
                });
            }
            None => {
                shipped.shipped_path = Some(shipped.path.clone());
                out.push(shipped);
            }
        }
    }
    out.append(&mut owned);

    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

pub fn render_agent(original: &str, agent: &AgentFile) -> Result<String> {
    let parsed_fm =
        parse_frontmatter_map(original).map_err(|detail| CoreError::AgentFileMalformed {
            path: PathBuf::from(&agent.path),
            detail,
        })?;
    let current = parse_agent(Path::new(&agent.path), &agent.source, original);
    if let Some(detail) = current.parse_error {
        return Err(CoreError::AgentFileMalformed {
            path: PathBuf::from(&agent.path),
            detail,
        });
    }
    let empty_map = serde_yaml::Mapping::new();
    let fm_map = parsed_fm.map.as_ref().unwrap_or(&empty_map);
    let was_strict_yaml = parsed_fm.was_strict_yaml;
    let mut patch = FmPatch::default();
    for (key, was, now) in [
        (KEY_NAME, &current.name, &agent.name),
        (KEY_DESCRIPTION, &current.description, &agent.description),
    ] {
        if was.trim() != now.trim() {
            patch.set.push((key.into(), FmValue::Str(now.clone())));
        }
    }
    let tools_unchanged = current.field_warnings.contains_key(KEY_TOOLS)
        && agent.tools == current.tools
        && agent.tools_explicit == current.tools_explicit;
    let wants_explicit_tools = agent.tools_explicit || !agent.tools.is_empty();
    if !tools_unchanged {
        if wants_explicit_tools {
            if agent.tools.is_empty() {
                if !(current.tools_explicit && current.tools.is_empty()) {
                    patch
                        .set
                        .push((KEY_TOOLS.into(), FmValue::List(Vec::new())));
                }
            } else if current.tools != agent.tools || !current.tools_explicit {
                patch
                    .set
                    .push((KEY_TOOLS.into(), FmValue::Str(agent.tools.join(", "))));
            }
        } else if current.tools_explicit || !current.tools.is_empty() {
            patch.remove.push(KEY_TOOLS.into());
        }
    }
    let skills_unchanged =
        current.field_warnings.contains_key(KEY_SKILLS) && agent.skills == current.skills;
    if !skills_unchanged {
        if agent.skills.is_empty() {
            if !current.skills.is_empty() {
                patch.remove.push(KEY_SKILLS.into());
            }
        } else if current.skills != agent.skills {
            patch
                .set
                .push((KEY_SKILLS.into(), FmValue::Str(agent.skills.join(", "))));
        }
    }
    let opt_trimmed = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let current_model = opt_trimmed(&current.model).map(|m| canonical_claude_model(&m));
    let next_model = opt_trimmed(&agent.model).map(|m| canonical_claude_model(&m));
    let current_color = opt_trimmed(&current.color);
    let next_color = opt_trimmed(&agent.color);
    let current_memory = opt_trimmed(&current.memory);
    let next_memory = opt_trimmed(&agent.memory);
    let current_category = opt_trimmed(&current.category);
    let next_category = opt_trimmed(&agent.category);
    let current_effort = opt_trimmed(&current.effort);
    let next_effort = opt_trimmed(&agent.effort);
    let effective_mode = agent
        .permission_mode
        .filter(|m| !(*m == PermissionMode::BypassPermissions && agent.source != "user"))
        .map(|m| m.as_str().to_string());
    let current_mode = current.permission_mode.map(|m| m.as_str().to_string());
    for (key, was, now) in [
        (KEY_MODEL, &current_model, &next_model),
        (KEY_COLOR, &current_color, &next_color),
        (KEY_MEMORY, &current_memory, &next_memory),
        (KEY_CATEGORY, &current_category, &next_category),
        (KEY_EFFORT, &current_effort, &next_effort),
        (KEY_PERMISSION_MODE, &current_mode, &effective_mode),
    ] {
        match now {
            Some(v) => {
                if was.as_deref() != Some(v.as_str()) {
                    patch.set.push((key.into(), FmValue::Str(v.clone())));
                }
            }
            None => {
                if was.is_some() {
                    patch.remove.push(key.into());
                }
            }
        }
    }

    let prompt_changed = agent.prompt.replace("\r\n", "\n") != current.prompt.replace("\r\n", "\n");
    let has_edit =
        original.is_empty() || prompt_changed || !patch.set.is_empty() || !patch.remove.is_empty();
    if has_edit {
        // WHY: Claude Code skips agent files whose frontmatter lacks name or description, so saved edits fill missing ones in.
        let mut synth = Vec::new();
        for (key, now) in [
            (KEY_NAME, &agent.name),
            (KEY_DESCRIPTION, &agent.description),
        ] {
            if !now.trim().is_empty()
                && !current.field_warnings.contains_key(key)
                && yaml_text_missing(fm_map, key)
                && !patch.set.iter().any(|(k, _)| k == key)
            {
                synth.push((key.into(), FmValue::Str(now.clone())));
            }
        }
        if !synth.is_empty() {
            patch.set.splice(0..0, synth);
        }
    }

    let patched = if patch.set.is_empty() && patch.remove.is_empty() {
        original.to_string()
    } else {
        let out = patch_frontmatter(original, &patch)?;
        if was_strict_yaml
            && let Some((new_block, _)) = extract_block(&out)
            && let Err(e) = serde_yaml::from_str::<serde_yaml::Value>(new_block)
        {
            let clean = e.to_string();
            return Err(CoreError::AgentFileMalformed {
                path: PathBuf::from(&agent.path),
                detail: format!(
                    "Saving this change would break the file's YAML ({}). Edit the file on disk instead.",
                    clean.trim_end_matches('.')
                ),
            });
        }
        out
    };
    if !prompt_changed {
        return Ok(patched);
    }

    let (head_len, joint) = match extract_block(&patched) {
        Some((_, offset)) if !patched[..offset].ends_with('\n') => (offset, first_eol(original)),
        Some((_, offset)) => (offset, ""),
        None => (bom_len(&patched), ""),
    };
    let (head, body) = patched.split_at(head_len);
    let gap = body.strip_suffix(current.prompt.as_str()).unwrap_or("");
    let kept = current.prompt.trim_end_matches(['\r', '\n']).len();
    let trail = if current.prompt.is_empty() {
        "\n".to_string()
    } else {
        current.prompt[kept..].replace("\r\n", "\n")
    };
    let text = format!("{}{trail}", agent.prompt.trim_end_matches(['\r', '\n']));
    let prompt = match_eol(original, &current.prompt, &text);
    Ok(format!("{head}{joint}{gap}{prompt}"))
}

pub fn save_agent(agent: &AgentFile, store_root: Option<&Path>) -> Result<AgentFile> {
    let path = PathBuf::from(&agent.path);
    reject_managed_link(&path, store_root)?;
    let (original, existed) = match std::fs::metadata(&path) {
        Ok(meta) => {
            if meta.len() > MAX_AGENT_BYTES {
                return Err(CoreError::AgentFileTooLarge {
                    path,
                    max_bytes: MAX_AGENT_BYTES,
                });
            }
            if meta.permissions().readonly() {
                return Err(CoreError::AgentFileReadOnly { path });
            }
            let text = std::fs::read_to_string(&path)?;
            if let Some(expected) = agent.fingerprint.as_deref()
                && sha256_hex(text.as_bytes()) != expected
            {
                return Err(CoreError::AgentFileConflict { path });
            }
            (text, true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if agent.fingerprint.is_some() {
                return Err(CoreError::AgentFileConflict { path });
            }
            (String::new(), false)
        }
        Err(e) => return Err(e.into()),
    };
    let contents = render_agent(&original, agent)?;
    if contents.len() as u64 > MAX_AGENT_BYTES {
        return Err(CoreError::AgentFileTooLarge {
            path,
            max_bytes: MAX_AGENT_BYTES,
        });
    }
    if !existed || contents != original {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, contents.as_bytes())?;
    }
    let mut saved = parse_agent(&path, &agent.source, &contents);
    saved.plugin = agent.plugin.clone();
    saved.shipped_path = agent.shipped_path.clone();
    saved.modified = agent.shipped_path.is_some();
    Ok(saved)
}

pub fn delete_agent(path: &Path, store_root: Option<&Path>) -> Result<()> {
    reject_managed_link(path, store_root)?;
    std::fs::remove_file(path)?;
    Ok(())
}

fn reject_managed_link(path: &Path, store_root: Option<&Path>) -> Result<()> {
    if store_root.is_some_and(|root| link_targets_store(path, root)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is managed by Hyprlayer and cannot be edited or deleted; duplicate it to create a personal agent",
                path.display()
            ),
        )
        .into());
    }
    Ok(())
}

pub(crate) fn link_targets_store(path: &Path, store_root: &Path) -> bool {
    if let Ok(target) = std::fs::read_link(path) {
        let resolved = if target.is_absolute() {
            target
        } else {
            path.parent().unwrap_or_else(|| Path::new("")).join(target)
        };
        if path_is_within(&resolved, store_root) {
            return true;
        }
    }
    // The agents directory itself may be the symlink into the store (an atomic
    // pair switch), leaving each file a plain entry read_link cannot classify;
    // canonicalizing the file catches that layout. The read_link check above
    // still covers dangling per-file links, which canonicalize refuses.
    std::fs::canonicalize(path).is_ok_and(|canonical| path_is_within(&canonical, store_root))
        || is_store_file(path, store_root)
}

// WHY: where Windows refuses a symlink the CLI makes a hard link, which reads as an ordinary file: only being
// the same file as one in the store tells it from the person's own, even one with the same content.
pub(crate) fn is_store_file(path: &Path, store_root: &Path) -> bool {
    let Some(file) = path
        .is_file()
        .then(|| File::open(path).ok())
        .flatten()
        .filter(may_have_other_names)
        .and_then(|file| Handle::from_file(file).ok())
    else {
        return false;
    };
    let (namesakes, others): (Vec<_>, Vec<_>) = walkdir::WalkDir::new(store_root)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .partition(|entry| Some(entry.file_name()) == path.file_name());
    namesakes
        .iter()
        .chain(&others)
        .any(|entry| Handle::from_path(entry.path()).is_ok_and(|stored| stored == file))
}

#[cfg(unix)]
fn may_have_other_names(file: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    file.metadata().map_or(true, |m| m.nlink() > 1)
}

#[cfg(windows)]
fn may_have_other_names(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` keeps the handle open for the call, and `info` outlives it.
    let read = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0;
    !read || info.nNumberOfLinks > 1
}

pub(crate) fn path_is_within(path: &Path, root: &Path) -> bool {
    let Some(path) = absolute_lexical(path) else {
        return false;
    };
    let Some(root) = absolute_lexical(root) else {
        return false;
    };
    if path.starts_with(&root) {
        return true;
    }
    match (std::fs::canonicalize(path), std::fs::canonicalize(root)) {
        (Ok(path), Ok(root)) => path.starts_with(root),
        _ => false,
    }
}

// Every real caller (agent files under a `.claude`/store root, both always
// absolute) already passes an absolute path; a relative one is treated as
// unverifiable rather than resolved against the process cwd, which would be
// an ambient read core must not perform.
fn absolute_lexical(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if normalized.file_name().is_some() {
                    normalized.pop();
                }
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    Some(normalized)
}

pub fn file_stem_for(name: &str) -> String {
    let slug: String = name
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let collapsed = slug
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if collapsed.is_empty() {
        "agent".to_string()
    } else {
        collapsed
    }
}

pub fn context_candidates(worktree: Option<&Path>) -> Vec<AgentContextFile> {
    let Some(wt) = worktree else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if wt.join("CLAUDE.md").is_file() {
        out.push(AgentContextFile {
            path: "CLAUDE.md".into(),
            note: "project root".into(),
        });
    }
    if let Ok(entries) = std::fs::read_dir(wt.join(".claude/rules")) {
        let mut rules: Vec<String> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(String::from))
            .collect();
        rules.sort();
        for file in rules {
            let stem = file.trim_end_matches(".md").replace('-', " ");
            out.push(AgentContextFile {
                path: format!(".claude/rules/{file}"),
                note: stem,
            });
        }
    }
    if let Ok(entries) = std::fs::read_dir(wt.join("docs/adr")) {
        let count = entries
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("md"))
            .count();
        if count > 0 {
            out.push(AgentContextFile {
                path: "docs/adr/".into(),
                note: format!("{count} decisions"),
            });
        }
    }
    out
}

pub fn mcp_servers(worktree: Option<&Path>, home: Option<&Path>) -> Vec<AgentMcpServer> {
    let mut out: Vec<AgentMcpServer> = Vec::new();
    let mut sources: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Some(wt) = worktree {
        sources.push((wt.join(".mcp.json"), "project"));
    }
    if let Some(home) = home {
        sources.push((home.join(".claude.json"), "user"));
    }
    for (file, scope) in sources {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(servers) = json.get("mcpServers").and_then(|m| m.as_object()) else {
            continue;
        };
        for (name, cfg) in servers {
            if out.iter().any(|s| s.name == *name) {
                continue;
            }
            let transport =
                cfg.get("type")
                    .and_then(|t| t.as_str())
                    .unwrap_or(if cfg.get("url").is_some() {
                        "http"
                    } else {
                        "stdio"
                    });
            out.push(AgentMcpServer {
                name: name.clone(),
                scope: scope.into(),
                transport: transport.to_string(),
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn agent_deny_rules(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| !n.contains(['(', ')', ',']))
        .map(|n| format!("Agent({n})"))
        .collect()
}

pub fn export_agent(agent: &AgentFile, overlay: &AgentOverlay, dir: &Path) -> Result<String> {
    std::fs::create_dir_all(dir)?;
    let target = dir.join(format!("{}.agent.json", file_stem_for(&agent.name)));
    let harness = overlay.harness.unwrap_or(Harness::Claude);
    let model = match harness {
        Harness::Claude => agent
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(canonical_claude_model),
        other => overlay.harness_model(other).map(str::to_string),
    };
    let effort = effective_effort(agent, overlay);
    let permission_mode = effective_permission_mode(agent, overlay)
        .filter(|m| !(harness == Harness::Opencode && *m == PermissionMode::Auto));
    let tools = (harness != Harness::Codex && (agent.tools_explicit || !agent.tools.is_empty()))
        .then(|| agent.tools.clone());
    let disallowed_tools = (harness != Harness::Codex && !agent.disallowed_tools.is_empty())
        .then(|| agent.disallowed_tools.clone());
    let skills =
        (harness == Harness::Claude && !agent.skills.is_empty()).then(|| agent.skills.clone());
    let memory = (harness == Harness::Claude)
        .then(|| agent.memory.clone())
        .flatten();
    let exported_overlay = AgentOverlay {
        effort: None,
        harness: overlay.harness,
        folder: overlay.folder.clone(),
        status: overlay.status,
        permission_mode: None,
        rules: overlay.rules.clone(),
        network: matches!(harness, Harness::Claude | Harness::Codex)
            .then_some(overlay.network)
            .flatten(),
        outside_worktree: matches!(harness, Harness::Claude | Harness::Codex)
            .then_some(overlay.outside_worktree)
            .flatten(),
        context: overlay.context.clone(),
        delegates: if harness != Harness::Antigravity {
            overlay.delegates.clone()
        } else {
            Vec::new()
        },
        visibility: overlay.visibility.clone(),
        collaborators: overlay.collaborators.clone(),
        restrict_skills: matches!(harness, Harness::Claude | Harness::Opencode)
            .then_some(overlay.restrict_skills)
            .flatten(),
        harness_models: BTreeMap::new(),
    };
    let mut body = serde_json::Map::new();
    body.insert("name".into(), serde_json::json!(agent.name));
    body.insert("description".into(), serde_json::json!(agent.description));
    if let Some(tools) = tools {
        body.insert("tools".into(), serde_json::json!(tools));
    }
    if let Some(disallowed) = disallowed_tools {
        body.insert("disallowedTools".into(), serde_json::json!(disallowed));
    }
    if let Some(skills) = skills {
        body.insert("skills".into(), serde_json::json!(skills));
    }
    if let Some(model) = model {
        body.insert("model".into(), serde_json::json!(model));
    }
    if let Some(effort) = effort {
        body.insert("effort".into(), serde_json::json!(effort));
    }
    if let Some(mode) = permission_mode {
        body.insert("permissionMode".into(), serde_json::json!(mode));
    }
    if let Some(memory) = memory {
        body.insert("memory".into(), serde_json::json!(memory));
    }
    if let Some(color) = &agent.color {
        body.insert("color".into(), serde_json::json!(color));
    }
    if let Some(category) = &agent.category {
        body.insert("category".into(), serde_json::json!(category));
    }
    body.insert("prompt".into(), serde_json::json!(agent.prompt));
    if !exported_overlay.is_empty() {
        body.insert("hyprlayer".into(), serde_json::json!(exported_overlay));
    }
    std::fs::write(
        &target,
        serde_json::to_string_pretty(&serde_json::Value::Object(body)).unwrap_or_default(),
    )?;
    Ok(target.to_string_lossy().into_owned())
}
