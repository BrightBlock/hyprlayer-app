use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use hyprlayer_models::{AgentControlLevel, Harness, PermissionMode, RuntimeEvent};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::{RwLock, broadcast};

use crate::agents::AgentOverlay;
use crate::branch_prefix::BranchPrefix;
use crate::error::{CoreError, Result};
use crate::opencode::support::opencode_model_is_supported;
use crate::process::binaries::BinaryKind;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeybindingSettings {
    pub overrides: HashMap<String, Option<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PromptSettings {
    pub builtin_bodies: HashMap<String, String>,
    pub custom: Vec<CustomPrompt>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomPrompt {
    pub id: String,
    pub name: String,
    pub body: String,
    pub overrides: HashMap<String, String>,
    pub chord: Option<String>,
    pub pinned: bool,
}

pub const AGENT_OVERLAY_VERSION: u32 = 1;

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentLibrarySettings {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub overlay_version: u32,
    pub folders: Vec<String>,
    pub overlays: HashMap<String, AgentOverlay>,
    pub default_agent: Option<String>,
    pub group_uncategorized: bool,
    pub closed_folders: Vec<String>,
}

impl Default for AgentLibrarySettings {
    fn default() -> Self {
        Self {
            overlay_version: 0,
            folders: Vec::new(),
            overlays: HashMap::new(),
            default_agent: None,
            group_uncategorized: true,
            closed_folders: Vec::new(),
        }
    }
}

impl AgentLibrarySettings {
    pub fn migrate_overlays(&mut self) {
        self.migrate_overlays_from(None);
    }

    pub fn migrate_overlays_from(&mut self, stored: Option<&AgentLibrarySettings>) {
        if self.overlay_version >= AGENT_OVERLAY_VERSION {
            return;
        }
        let prior = stored.filter(|s| s.overlay_version >= AGENT_OVERLAY_VERSION);
        for (key, overlay) in &mut self.overlays {
            let kept = prior.and_then(|s| s.overlays.get(key));
            overlay.strip_legacy_defaults_keeping(kept);
        }
        self.overlays.retain(|_, overlay| !overlay.is_empty());
        self.overlay_version = AGENT_OVERLAY_VERSION;
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    #[serde(default, deserialize_with = "deserialize_binary_overrides")]
    pub binary_overrides: HashMap<BinaryKind, String>,
    pub worktree_root: Option<String>,
    pub repos_root: Option<String>,
    pub git: GitSettings,
    pub keybindings: KeybindingSettings,
    pub prompts: PromptSettings,
    pub agents: AgentLibrarySettings,
    pub providers: ProviderSettings,
    pub notifications: NotificationSettings,
    pub quit: QuitSettings,
    pub tab_titles: TabTitleSettings,
    pub recaps: RecapSettings,
    pub multiplexer: MultiplexerSettings,
    pub goals: GoalSettings,
    pub agent_control: AgentControlSettings,
    pub full_disk_access_notice_dismissed: bool,
}

impl AppSettings {
    fn normalize(&mut self) -> bool {
        let opencode = &mut self.providers.opencode;
        let selected_len = opencode.selected_models.len();
        opencode
            .selected_models
            .retain(|model| opencode_model_is_supported(model));
        let mut changed = selected_len != opencode.selected_models.len();

        if let Some(legacy_path) = self.binary_overrides.remove(&BinaryKind::Antigravity) {
            if self
                .providers
                .antigravity
                .binary_path
                .as_deref()
                .is_none_or(str::is_empty)
            {
                self.providers.antigravity.binary_path = Some(legacy_path);
            }
            changed = true;
        }

        for model in [&mut opencode.default_model, &mut opencode.commit_model] {
            if model
                .as_deref()
                .is_some_and(|model| !opencode_model_is_supported(model))
            {
                *model = None;
                changed = true;
            }
        }

        match &mut self.agent_control.lead {
            None => {
                self.agent_control.lead = Some(LeadSettings::default());
                changed = true;
            }
            Some(lead) => {
                changed |= crate::lead::refresh_retired_rules(&mut lead.rules);
                if lead.harness.is_some_and(|h| !h.supports_lead()) {
                    lead.harness = None;
                    changed = true;
                }
                let projects_len = lead.project_harnesses.len();
                lead.project_harnesses.retain(|_, h| h.supports_lead());
                changed |= lead.project_harnesses.len() != projects_len;
            }
        }

        for model in [&mut self.tab_titles.model, &mut self.goals.evaluator_model] {
            if model.as_deref().is_some_and(|model| {
                model
                    .get(.."opencode:".len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("opencode:"))
                    && !opencode_model_is_supported(model)
            }) {
                *model = None;
                changed = true;
            }
        }

        changed
    }

    // A title model that only restates the outgoing harness's own default was never a
    // deliberate pin: the picker shows the resolved default as its value, so selecting it
    // is indistinguishable from leaving it unset. Drop it so the new harness's default wins.
    fn refollow_title_model(&mut self, previous_harness: Option<&str>) {
        if self.providers.default_harness.as_deref() == previous_harness {
            return;
        }
        if self.tab_titles.model.as_deref()
            == Some(TabTitleSettings::default_model_for(previous_harness))
        {
            self.tab_titles.model = None;
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TabTitleSettings {
    pub enabled: bool,
    pub model: Option<String>,
}

impl Default for TabTitleSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            model: None,
        }
    }
}

impl TabTitleSettings {
    pub fn default_model_for(default_harness: Option<&str>) -> &'static str {
        Harness::from_default_setting(default_harness).title_model()
    }

    pub fn effective_model<'a>(&'a self, providers: &ProviderSettings) -> &'a str {
        if let Some(explicit) = self.model.as_deref().filter(|m| !m.is_empty()) {
            return explicit;
        }
        Self::default_model_for(providers.default_harness.as_deref())
    }
}

/// A short recap of a turn that finished while the user was away, on the tab-title model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RecapSettings {
    pub enabled: bool,
}

impl Default for RecapSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// A new goal's limits, named as `GoalLimits` names them; plain numbers, since a goal is never unlimited.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GoalSettings {
    pub max_iterations: u32,
    pub max_cost_usd: f64,
    pub max_tokens: u32,
    pub max_active_secs: u32,
    pub evaluator_model: Option<String>,
}

impl Default for GoalSettings {
    fn default() -> Self {
        Self {
            max_iterations: 10,
            max_cost_usd: 10.0,
            max_tokens: 2_000_000,
            max_active_secs: 3_600,
            evaluator_model: None,
        }
    }
}

impl GoalSettings {
    pub fn effective_evaluator_model<'a>(&'a self, providers: &ProviderSettings) -> &'a str {
        if let Some(explicit) = self.evaluator_model.as_deref().filter(|m| !m.is_empty()) {
            return explicit;
        }
        TabTitleSettings::default_model_for(providers.default_harness.as_deref())
    }
}

/// What an agent may ask of the runtime, and the fan-out limits on agents that spawn agents.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentControlSettings {
    pub level: AgentControlLevel,
    pub max_depth: u32,
    pub max_live_children: u32,
    pub max_agent_hops: u32,
    // `None` only on a save from a desktop that predates the Lead; the store keeps the stored one.
    #[serde(default)]
    pub lead: Option<LeadSettings>,
}

impl AgentControlSettings {
    pub fn lead(&self) -> LeadSettings {
        self.lead.clone().unwrap_or_default()
    }
}

impl Default for AgentControlSettings {
    fn default() -> Self {
        Self {
            level: AgentControlLevel::Full,
            max_depth: 2,
            max_live_children: 4,
            max_agent_hops: 6,
            lead: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "LeadSettingsWire", into = "LeadSettingsWire")]
pub struct LeadSettings {
    pub enabled: bool,
    /// The engine every project's Lead starts on; `None` means claude.
    pub harness: Option<Harness>,
    /// A project's own choice, which wins over `harness`.
    pub project_harnesses: BTreeMap<String, Harness>,
    /// The one model claude's Lead had before each engine kept its own; claude's entry in
    /// `engine_models` wins, and a save writes both for a peer that knows only these.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Each engine's Lead model and effort, by `Harness::as_str`, so a peer keeps the entry of
    /// an engine it doesn't know.
    pub engine_models: BTreeMap<String, LeadModelSettings>,
    pub max_live_children: u32,
    pub rules: Vec<GuardrailRule>,
    pub projects: BTreeMap<String, LeadRuleScope>,
    // `None` reads as Auto, and on a save from a desktop that predates the field keeps the stored one.
    pub permission_mode: LeadPermissionMode,
    pub remote_control: BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LeadModelSettings {
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl LeadSettings {
    pub fn model_settings(&self, harness: Harness) -> LeadModelSettings {
        self.engine_models
            .get(harness.as_str())
            .cloned()
            .unwrap_or_else(|| {
                if harness == Harness::default() {
                    LeadModelSettings {
                        model: self.model.clone(),
                        effort: self.effort.clone(),
                    }
                } else {
                    LeadModelSettings::default()
                }
            })
    }

    pub fn set_model_settings(&mut self, harness: Harness, chosen: LeadModelSettings) {
        if harness == Harness::default() {
            self.model.clone_from(&chosen.model);
            self.effort.clone_from(&chosen.effort);
        }
        self.engine_models.insert(harness.as_str().into(), chosen);
    }

    /// A desktop that predates `engine_models` sends none: the stored entries stay, except
    /// claude's, which its `model` and `effort` speak for.
    fn keep_engine_models(&mut self, stored: &Self) {
        if self.engine_models.is_empty() {
            self.engine_models.clone_from(&stored.engine_models);
            self.engine_models.remove(Harness::default().as_str());
        }
    }

    pub fn launch_model(
        &self,
        harness: Harness,
        providers: &ProviderSettings,
    ) -> LeadModelSettings {
        crate::agent::provider_model_defaults(harness, self.model_settings(harness), providers)
    }

    pub fn harness(&self, project_path: &str) -> Harness {
        self.project_harnesses
            .get(project_path)
            .copied()
            .or(self.harness)
            .filter(|harness| harness.supports_lead())
            .unwrap_or_default()
    }

    pub fn permission_mode(&self) -> PermissionMode {
        self.permission_mode.0.unwrap_or(PermissionMode::Auto)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct LeadPermissionMode(pub Option<PermissionMode>);

// Tolerant, so one unknown mode cannot fail the whole settings file and reset it.
impl<'de> Deserialize<'de> for LeadPermissionMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let mode = raw.as_str().and_then(PermissionMode::try_parse);
        if mode.is_none() && !raw.is_null() {
            tracing::warn!("unknown Lead permission mode {raw}; using Auto");
        }
        Ok(Self(mode))
    }
}

impl Default for LeadSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            harness: None,
            project_harnesses: BTreeMap::new(),
            model: None,
            effort: None,
            engine_models: BTreeMap::new(),
            max_live_children: 6,
            rules: crate::lead::default_rules(),
            projects: BTreeMap::new(),
            permission_mode: LeadPermissionMode(None),
            remote_control: BTreeSet::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LeadSettingsWire {
    enabled: bool,
    harness: Option<Harness>,
    project_harnesses: BTreeMap<String, Harness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    engine: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    project_engines: BTreeMap<String, String>,
    model: Option<String>,
    effort: Option<String>,
    engine_models: BTreeMap<String, LeadModelSettings>,
    max_live_children: u32,
    rules: Vec<GuardrailRule>,
    projects: BTreeMap<String, LeadRuleScope>,
    permission_mode: LeadPermissionMode,
    remote_control: BTreeSet<String>,
}

impl Default for LeadSettingsWire {
    fn default() -> Self {
        Self::from(LeadSettings::default())
    }
}

fn parse_lead_engine(raw: &str) -> Option<Harness> {
    Harness::parse_strict(raw).filter(|h| h.supports_lead())
}

impl From<LeadSettings> for LeadSettingsWire {
    fn from(lead: LeadSettings) -> Self {
        let (harness, engine) = match lead.harness {
            Some(chosen) if chosen.requires_compat_engine_field() => {
                (None, Some(chosen.as_str().into()))
            }
            other => (other, None),
        };
        let mut project_harnesses = BTreeMap::new();
        let mut project_engines = BTreeMap::new();
        for (path, chosen) in lead.project_harnesses {
            if chosen.requires_compat_engine_field() {
                project_engines.insert(path, chosen.as_str().into());
            } else {
                project_harnesses.insert(path, chosen);
            }
        }
        Self {
            enabled: lead.enabled,
            harness,
            project_harnesses,
            engine,
            project_engines,
            model: lead.model,
            effort: lead.effort,
            engine_models: lead.engine_models,
            max_live_children: lead.max_live_children,
            rules: lead.rules,
            projects: lead.projects,
            permission_mode: lead.permission_mode,
            remote_control: lead.remote_control,
        }
    }
}

impl From<LeadSettingsWire> for LeadSettings {
    fn from(wire: LeadSettingsWire) -> Self {
        let harness = wire
            .engine
            .as_deref()
            .and_then(parse_lead_engine)
            .or(wire.harness);
        let mut project_harnesses = wire.project_harnesses;
        for (path, raw) in wire.project_engines {
            if let Some(chosen) = parse_lead_engine(&raw).filter(|h| h.supports_lead()) {
                project_harnesses.insert(path, chosen);
            }
        }
        Self {
            enabled: wire.enabled,
            harness,
            project_harnesses,
            model: wire.model,
            effort: wire.effort,
            engine_models: wire.engine_models,
            max_live_children: wire.max_live_children,
            rules: wire.rules,
            projects: wire.projects,
            permission_mode: wire.permission_mode,
            remote_control: wire.remote_control,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GuardrailRule {
    pub id: String,
    pub title: String,
    pub text: String,
    pub enabled: bool,
}

impl Default for GuardrailRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            text: String::new(),
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeadRuleScope {
    InheritAndFile,
    #[default]
    InheritOnly,
}

// Tolerant, so one unknown scope cannot fail the whole settings file and reset it.
impl<'de> Deserialize<'de> for LeadRuleScope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        Ok(match raw.as_str() {
            Some("inherit_and_file") => Self::InheritAndFile,
            Some("inherit_only") => Self::InheritOnly,
            _ => {
                tracing::warn!("unknown Lead rule scope {raw}; using Inherit only");
                Self::default()
            }
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationSettings {
    pub enabled: bool,
    pub sound: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            sound: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QuitSettings {
    pub confirm: bool,
}

impl Default for QuitSettings {
    fn default() -> Self {
        Self { confirm: true }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderSettings {
    pub default_harness: Option<String>,
    pub claude: ClaudeSettings,
    pub opencode: OpenCodeSettings,
    pub ollama: OllamaSettings,
    pub codex: CodexSettings,
    pub antigravity: AntigravitySettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpencodeDefault {
    Omit,
    FallbackToOllama,
    OwnOnly,
}

#[derive(Debug, Clone, Copy)]
pub struct SavedPick<'a> {
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub selected: &'a [String],
    pub commit_model: Option<&'a str>,
    pub commit_effort: Option<&'a str>,
    pub default_commit_model: Option<&'static str>,
    pub default_commit_effort: Option<&'static str>,
    model_flag: fn(&str) -> Option<String>,
}

impl SavedPick<'_> {
    pub fn preferred_model(&self) -> Option<String> {
        self.model
            .into_iter()
            .chain(self.selected.iter().map(String::as_str))
            .find(|m| !m.is_empty())
            .map(str::to_string)
    }

    pub fn effective_commit_model(&self) -> Option<String> {
        self.commit_model
            .map(str::to_string)
            .or_else(|| self.default_commit_model.map(str::to_string))
            .or_else(|| self.model.map(str::to_string))
            .or_else(|| self.selected.first().cloned())
    }

    pub fn effective_commit_effort(&self) -> Option<String> {
        self.commit_effort
            .or(self.default_commit_effort)
            .map(str::to_string)
    }

    pub fn launch_model(&self, key: &str) -> Option<String> {
        (self.model_flag)(key)
    }
}

fn non_empty_model(raw: &str) -> Option<String> {
    (!raw.is_empty()).then(|| raw.to_string())
}

impl ProviderSettings {
    pub fn saved(&self, harness: Harness, opencode: OpencodeDefault) -> SavedPick<'_> {
        match harness {
            Harness::Claude => {
                let s = &self.claude;
                SavedPick {
                    model: s.default_model.as_deref(),
                    effort: s.default_effort.as_deref(),
                    selected: &[],
                    commit_model: s.commit_model.as_deref(),
                    commit_effort: s.commit_effort.as_deref(),
                    default_commit_model: Some("sonnet"),
                    default_commit_effort: Some("medium"),
                    model_flag: claude_model_flag,
                }
            }
            Harness::Codex => {
                let s = &self.codex;
                SavedPick {
                    model: s.default_model.as_deref(),
                    effort: s.default_effort.as_deref(),
                    selected: &s.selected_models,
                    commit_model: s.commit_model.as_deref(),
                    commit_effort: s.commit_effort.as_deref(),
                    default_commit_model: None,
                    default_commit_effort: Some("medium"),
                    model_flag: non_empty_model,
                }
            }
            Harness::Antigravity => {
                let s = &self.antigravity;
                SavedPick {
                    model: s.default_model.as_deref(),
                    effort: s.default_effort.as_deref(),
                    selected: &s.selected_models,
                    commit_model: s.commit_model.as_deref(),
                    commit_effort: s.commit_effort.as_deref(),
                    default_commit_model: None,
                    default_commit_effort: None,
                    model_flag: non_empty_model,
                }
            }
            Harness::Opencode => {
                let s = &self.opencode;
                let model = match opencode {
                    OpencodeDefault::Omit => None,
                    OpencodeDefault::FallbackToOllama => s
                        .default_model
                        .as_deref()
                        .or(self.ollama.default_model.as_deref()),
                    OpencodeDefault::OwnOnly => s.default_model.as_deref(),
                };
                SavedPick {
                    model,
                    effort: None,
                    selected: &s.selected_models,
                    commit_model: s.commit_model.as_deref(),
                    commit_effort: None,
                    default_commit_model: None,
                    default_commit_effort: None,
                    model_flag: non_empty_model,
                }
            }
        }
    }

    pub fn launch_model(harness: Harness, key: &str) -> Option<String> {
        Self::default()
            .saved(harness, OpencodeDefault::Omit)
            .launch_model(key)
    }

    /// The model a new chat on `harness` launches with when none is asked for. `None` launches
    /// the harness's own default: opencode reads the one Settings writes into its config.
    pub fn default_model(&self, harness: Harness) -> Option<String> {
        let pick = self.saved(harness, OpencodeDefault::Omit);
        pick.model.and_then(|m| pick.launch_model(m))
    }
}

/// Settings store a Claude model as the desktop's catalog key (`src/lib/domain/models.ts`);
/// claude takes its flag. `opus` is the catalog's Default, the model claude picks with no flag.
fn claude_model_flag(key: &str) -> Option<String> {
    let flag = match key {
        "" | "opus" => return None,
        "sonnet-1m" => "sonnet[1m]",
        "sonnet-4-6" => "claude-sonnet-4-6",
        "sonnet-4-6-1m" => "claude-sonnet-4-6[1m]",
        "opus-4-8" => "claude-opus-4-8",
        "opus-4-8-1m" => "claude-opus-4-8[1m]",
        "opus-4-7" => "claude-opus-4-7",
        "opus-4-7-1m" => "claude-opus-4-7[1m]",
        "opus-4-6" => "claude-opus-4-6",
        "opus-4-6-1m" => "claude-opus-4-6[1m]",
        "opus-4-1" => "claude-opus-4-1",
        other => other,
    };
    Some(flag.to_string())
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeSettings {
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
    pub commit_model: Option<String>,
    pub commit_effort: Option<String>,
    pub default_plan_mode: bool,
    pub visible_models: Option<Vec<String>>,
    pub seen_model_keys: Option<Vec<String>>,

    pub auth_mode: Option<String>,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub use_bedrock: bool,
    pub use_vertex: bool,
    pub chrome_enabled: bool,
}

// Hand-written so `{:?}` never prints the API key; the exhaustive destructure
// makes a new field a compile error until it is listed here.
impl std::fmt::Debug for ClaudeSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            default_model,
            default_effort,
            commit_model,
            commit_effort,
            default_plan_mode,
            visible_models,
            seen_model_keys,
            auth_mode,
            api_key,
            base_url,
            use_bedrock,
            use_vertex,
            chrome_enabled,
        } = self;
        f.debug_struct("ClaudeSettings")
            .field("default_model", default_model)
            .field("default_effort", default_effort)
            .field("commit_model", commit_model)
            .field("commit_effort", commit_effort)
            .field("default_plan_mode", default_plan_mode)
            .field("visible_models", visible_models)
            .field("seen_model_keys", seen_model_keys)
            .field("auth_mode", auth_mode)
            .field("api_key", &api_key.as_ref().map(|_| "<redacted>"))
            .field("base_url", base_url)
            .field("use_bedrock", use_bedrock)
            .field("use_vertex", use_vertex)
            .field("chrome_enabled", chrome_enabled)
            .finish()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OpenCodeSettings {
    pub default_model: Option<String>,
    pub commit_model: Option<String>,
    pub selected_models: Vec<String>,
}

pub const DEFAULT_OLLAMA_ENDPOINT: &str = "http://localhost:11434";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OllamaSettings {
    pub endpoint: Option<String>,
    pub selected_models: Vec<String>,
    pub default_model: Option<String>,
    pub commit_model: Option<String>,
}

impl OllamaSettings {
    pub fn effective_endpoint(&self) -> String {
        self.endpoint
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .unwrap_or(DEFAULT_OLLAMA_ENDPOINT)
            .trim_end_matches('/')
            .to_string()
    }

    pub fn reconcile_default(&mut self) {
        let in_selected = |v: &Option<String>| {
            v.as_deref().is_some_and(|def| {
                def.strip_prefix("ollama/")
                    .is_some_and(|id| self.selected_models.iter().any(|m| m == id))
            })
        };
        if !in_selected(&self.default_model) {
            self.default_model = None;
        }
        if !in_selected(&self.commit_model) {
            self.commit_model = None;
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodexSettings {
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
    pub commit_model: Option<String>,
    pub commit_effort: Option<String>,
    pub selected_models: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AntigravitySettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
    pub commit_model: Option<String>,
    pub commit_effort: Option<String>,
    pub selected_models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitSettings {
    pub branch_prefix: Option<String>,
    pub prefixes: Option<Vec<BranchPrefix>>,
    pub delete_branch_on_archive: bool,
    pub archive_on_merge: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_on_merge_since: Option<f64>,
    pub automerge: bool,
    pub prune_ignored_on_archive: bool,
}

pub const DEFAULT_BRANCH_PREFIX: &str = "hyprlayer/";

impl Default for GitSettings {
    fn default() -> Self {
        Self {
            branch_prefix: None,
            prefixes: None,
            delete_branch_on_archive: true,
            archive_on_merge: false,
            archive_on_merge_since: None,
            automerge: false,
            prune_ignored_on_archive: true,
        }
    }
}

impl GitSettings {
    pub fn effective_branch_prefix(&self) -> String {
        self.branch_prefix
            .as_deref()
            .filter(|p| !p.is_empty())
            .unwrap_or(DEFAULT_BRANCH_PREFIX)
            .to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MultiplexerSettings {
    pub enabled: bool,
    pub default_engine_id: String,
    pub notify_on_blocked: bool,
    pub persist_across_restarts: bool,
    /// App actions (Commit, Ship, plan builds, prompts) open the default engine instead of a chat.
    pub actions_in_cli: bool,
    pub engines: Vec<Engine>,
}

impl Default for MultiplexerSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            default_engine_id: DEFAULT_ENGINE_ID.to_string(),
            notify_on_blocked: true,
            persist_across_restarts: true,
            actions_in_cli: true,
            engines: Engine::builtins(),
        }
    }
}

impl MultiplexerSettings {
    /// The engine app actions open in, as the desktop's `resolveMultiplexer` + `defaultEngine` pick it; `None` opens a chat.
    pub fn action_engine(&self) -> Option<String> {
        if !self.enabled || !self.actions_in_cli {
            return None;
        }
        let builtins = Engine::builtins();
        let mut engines: Vec<&Engine> = self.engines.iter().filter(|e| !e.id.is_empty()).collect();
        engines.extend(
            builtins
                .iter()
                .filter(|b| !self.engines.iter().any(|e| e.id == b.id)),
        );
        engines
            .iter()
            .find(|e| e.id == self.default_engine_id && e.enabled)
            .or_else(|| engines.iter().find(|e| e.enabled))
            .or_else(|| engines.first())
            .map(|e| e.id.clone())
    }

    pub fn engine_enabled(&self, id: &str) -> bool {
        let builtins = Engine::builtins();
        self.engines
            .iter()
            .find(|e| e.id == id)
            .or_else(|| builtins.iter().find(|b| b.id == id))
            .is_some_and(|e| e.enabled)
    }
}

pub const DEFAULT_ENGINE_ID: &str = "claude-code";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Engine {
    pub id: String,
    pub label: String,
    pub glyph: String,
    pub accent_token: String,
    pub command: String,
    pub args: Vec<String>,
    pub enabled: bool,
    pub builtin: bool,
}

impl Engine {
    fn builtin(id: &str, label: &str, glyph: &str, accent_token: &str, command: &str) -> Self {
        Self {
            id: id.to_string(),
            label: label.to_string(),
            glyph: glyph.to_string(),
            accent_token: accent_token.to_string(),
            command: command.to_string(),
            args: Vec::new(),
            enabled: true,
            builtin: true,
        }
    }

    pub fn builtins() -> Vec<Engine> {
        vec![
            Engine::builtin(
                DEFAULT_ENGINE_ID,
                "Claude Code",
                "✻",
                "--color-accent",
                "claude",
            ),
            Engine::builtin("codex", "Codex", "◆", "--color-validate", "codex"),
            Engine::builtin("gemini", "Gemini", "✦", "--color-brand", "gemini"),
            Engine::builtin("antigravity", "Antigravity", "◉", "--color-commit", "agy"),
            Engine::builtin("opencode", "OpenCode", "◇", "--color-accent", "opencode"),
        ]
    }
}

pub struct SettingsStore {
    path: PathBuf,
    cache: RwLock<AppSettings>,
    changed: std::sync::OnceLock<broadcast::Sender<RuntimeEvent>>,
}

impl SettingsStore {
    pub fn load(dir: PathBuf) -> Self {
        let path = dir.join("settings.json");
        let mut settings = read_or_move_aside(&path);
        // WHY: migrate old default overlays in memory without writing settings.json until an explicit Save.
        settings.agents.migrate_overlays();
        if settings.normalize()
            && let Err(error) = persist_sync(&path, &settings)
        {
            tracing::warn!("could not persist normalized settings: {error}");
        }
        Self {
            path,
            cache: RwLock::new(settings),
            changed: std::sync::OnceLock::new(),
        }
    }

    /// Every write that changes a value then sends `SettingsChanged` here.
    pub fn announce_to(&self, events: broadcast::Sender<RuntimeEvent>) {
        let _ = self.changed.set(events);
    }

    pub async fn get(&self) -> AppSettings {
        self.cache.read().await.clone()
    }

    pub async fn update<F>(&self, mutate: F) -> Result<AppSettings>
    where
        F: FnOnce(&mut AppSettings),
    {
        let mut guard = self.cache.write().await;
        let stored_agents = guard.agents.clone();
        let mut next = guard.clone();
        let previous_harness = next.providers.default_harness.clone();
        let was_archive_on_merge = next.git.archive_on_merge;
        mutate(&mut next);
        if !was_archive_on_merge && next.git.archive_on_merge {
            next.git.archive_on_merge_since = Some(crate::store::now_ms());
        } else if !next.git.archive_on_merge {
            next.git.archive_on_merge_since = None;
        }
        next.agents.migrate_overlays_from(Some(&stored_agents));
        next.refollow_title_model(previous_harness.as_deref());
        next.normalize();
        persist(&self.path, &next).await?;
        let changed = serde_json::to_value(&*guard).ok() != serde_json::to_value(&next).ok();
        *guard = next.clone();
        if let Some(events) = self.changed.get().filter(|_| changed) {
            let _ = events.send(RuntimeEvent::SettingsChanged);
        }
        Ok(next)
    }

    pub async fn set(&self, mut settings: AppSettings) -> Result<()> {
        self.update(|s| {
            let stored = s.agent_control.lead.take();
            // Only their own RPCs write these, so a desktop's stale copy never undoes one.
            if let (Some(lead), Some(stored)) = (&mut settings.agent_control.lead, &stored) {
                lead.remote_control = stored.remote_control.clone();
                lead.project_harnesses = stored.project_harnesses.clone();
                lead.keep_engine_models(stored);
            }
            match &mut settings.agent_control.lead {
                None => settings.agent_control.lead = stored,
                Some(lead) if lead.permission_mode.0.is_none() => {
                    lead.permission_mode = stored.map(|l| l.permission_mode).unwrap_or_default();
                }
                Some(_) => {}
            }
            if s.git.archive_on_merge && settings.git.archive_on_merge {
                settings.git.archive_on_merge_since = s.git.archive_on_merge_since;
            }
            *s = settings;
        })
        .await
        .map(|_| ())
    }
}

fn deserialize_binary_overrides<'de, D>(
    deserializer: D,
) -> std::result::Result<HashMap<BinaryKind, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = HashMap::<String, String>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .filter_map(|(k, v)| {
            serde_json::from_value::<BinaryKind>(serde_json::Value::String(k))
                .ok()
                .map(|kind| (kind, v))
        })
        .collect())
}

/// An unreadable file is renamed aside rather than ignored: the next `update()`
/// would otherwise persist defaults over the user's keys and overrides.
fn read_or_move_aside(path: &std::path::Path) -> AppSettings {
    let failure = match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str(&raw) {
            Ok(settings) => return settings,
            Err(e) => e.to_string(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return AppSettings::default(),
        Err(e) => e.to_string(),
    };
    let aside = path.with_extension(format!("json.unreadable-{}", crate::store::now_ms() as u64));
    match std::fs::rename(path, &aside) {
        Ok(()) => tracing::error!(
            "{} is unreadable ({failure}); moved it to {} and started from defaults",
            path.display(),
            aside.display()
        ),
        Err(e) => tracing::error!(
            "{} is unreadable ({failure}) and could not be moved aside ({e}); \
             starting from defaults",
            path.display()
        ),
    }
    AppSettings::default()
}

fn persist_sync(path: &std::path::Path, settings: &AppSettings) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(settings)
        .map_err(|error| std::io::Error::other(format!("serialize settings: {error}")))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)
}

async fn persist(path: &std::path::Path, settings: &AppSettings) -> Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let json = serde_json::to_string_pretty(settings)
        .map_err(|e| CoreError::Io(std::io::Error::other(format!("serialize settings: {e}"))))?;

    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, json).await?;
    tokio::fs::rename(&tmp, path).await?;
    Ok(())
}
