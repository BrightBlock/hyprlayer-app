use std::collections::BTreeMap;

use hyprlayer_core::Harness;
use hyprlayer_core::agent_bundle::{AgentConflict, ConflictKind};
use hyprlayer_core::hyprcli::SETUP_CLI;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState};
use hyprlayer_core::runtime::settings_service::{
    CliInstallMethod, CliInstallMethodId, ToolInstallMethods,
};
use hyprlayer_core::runtime::setup::{
    LeadNeed, SetupStatus, ThoughtsStatus, ToolStatus, lead_need,
};
use hyprlayer_proto::Features;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SetupStep {
    Clis = 1,
    Lead = 2,
    Thoughts = 3,
}

impl SetupStep {
    pub const ALL: [Self; 3] = [Self::Clis, Self::Lead, Self::Thoughts];

    pub fn label(self) -> &'static str {
        match self {
            Self::Clis => "CLIs",
            Self::Lead => "Lead Engineer",
            Self::Thoughts => "Thoughts",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clis => "clis",
            Self::Lead => "lead",
            Self::Thoughts => "thoughts",
        }
    }

    pub fn index(self) -> u8 {
        self as u8
    }

    pub fn prev(self) -> Option<Self> {
        match self {
            Self::Clis => None,
            Self::Lead => Some(Self::Clis),
            Self::Thoughts => Some(Self::Lead),
        }
    }

    pub fn next(self) -> Option<Self> {
        match self {
            Self::Clis => Some(Self::Lead),
            Self::Lead => Some(Self::Thoughts),
            Self::Thoughts => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupStart {
    Unfinished,
    At(SetupStep),
    Rerun,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictAction {
    Replace,
    Keep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolLink {
    pub label: &'static str,
    pub url: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallItem {
    CliInstall,
    CliUpdate,
    Tool(BinaryKind),
}

impl InstallItem {
    pub fn kind(self) -> BinaryKind {
        match self {
            Self::CliInstall | Self::CliUpdate => BinaryKind::Hyprlayer,
            Self::Tool(kind) => kind,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualRow {
    pub kind: BinaryKind,
    pub label: String,
    pub command: String,
    pub method_id: CliInstallMethodId,
    pub locate: bool,
}

#[derive(Clone, Debug)]
pub struct InstallPlan {
    pub batch_managers: Vec<CliInstallMethod>,
    pub per_tool: Vec<(BinaryKind, Vec<CliInstallMethod>)>,
    pub manual: Vec<ManualRow>,
    pub update_only: bool,
    pub can_install: bool,
    pub can_self_update_cli: bool,
}

pub const AGENT_ORDER: [Harness; 4] = [
    Harness::Claude,
    Harness::Codex,
    Harness::Antigravity,
    Harness::Opencode,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeadChoice {
    pub saved: Option<Harness>,
    pub shown: Harness,
    pub unsupported: Option<Harness>,
}

pub fn supported_lead_harnesses(features: &Features) -> Vec<Harness> {
    Harness::lead_harnesses()
        .filter(|h| features.supports_lead_harness(h.as_str()))
        .collect()
}

pub fn server_supports_lead(harness: Harness, features: &Features) -> bool {
    harness.supports_lead() && features.supports_lead_harness(harness.as_str())
}

pub fn resolve_lead_choice(saved: Option<Harness>, features: &Features) -> LeadChoice {
    match saved.filter(|h| h.supports_lead()) {
        Some(h) if server_supports_lead(h, features) => LeadChoice {
            saved: Some(h),
            shown: h,
            unsupported: None,
        },
        Some(h) => LeadChoice {
            saved: Some(h),
            shown: Harness::default(),
            unsupported: Some(h),
        },
        None => LeadChoice {
            saved: None,
            shown: Harness::default(),
            unsupported: None,
        },
    }
}

pub fn parse_lead_harness_for(raw: &str, features: &Features) -> Option<Harness> {
    Harness::parse_strict(raw).filter(|h| server_supports_lead(*h, features))
}

const ALL_LEAD_HARNESSES: [Harness; 3] = [Harness::Claude, Harness::Codex, Harness::Antigravity];
const LEGACY_LEAD_HARNESSES: [Harness; 2] = [Harness::Claude, Harness::Codex];

pub fn lead_harnesses(antigravity_lead: bool) -> &'static [Harness] {
    if antigravity_lead {
        &ALL_LEAD_HARNESSES
    } else {
        &LEGACY_LEAD_HARNESSES
    }
}

pub fn is_lead_harness(harness: Harness, antigravity_lead: bool) -> bool {
    harness.supports_lead() && (antigravity_lead || harness != Harness::Antigravity)
}

pub fn effective_lead_harness(stored: Option<Harness>, antigravity_lead: bool) -> Harness {
    match stored {
        Some(h) if is_lead_harness(h, antigravity_lead) => h,
        Some(Harness::Claude | Harness::Codex | Harness::Antigravity | Harness::Opencode)
        | None => Harness::Claude,
    }
}

pub fn parse_lead_harness(raw: &str, antigravity_lead: bool) -> Option<Harness> {
    match raw {
        "claude" => Some(Harness::Claude),
        "codex" => Some(Harness::Codex),
        "antigravity" => Some(Harness::Antigravity),
        _ => None,
    }
    .filter(|h| is_lead_harness(*h, antigravity_lead))
}

pub fn harness_kind(harness: Harness) -> BinaryKind {
    match harness {
        Harness::Claude => BinaryKind::Claude,
        Harness::Codex => BinaryKind::Codex,
        Harness::Antigravity => BinaryKind::Antigravity,
        Harness::Opencode => BinaryKind::OpenCode,
    }
}

pub fn tool_name(kind: BinaryKind) -> &'static str {
    match kind {
        BinaryKind::Hyprlayer => "Hyprlayer CLI",
        BinaryKind::Git => "Git",
        BinaryKind::Claude => "Claude Code",
        BinaryKind::Codex => "Codex",
        BinaryKind::Antigravity => "Antigravity",
        BinaryKind::OpenCode => "OpenCode",
        BinaryKind::Gh => "GitHub CLI",
        BinaryKind::Ollama => "Ollama",
    }
}

pub fn tool_link(kind: BinaryKind) -> ToolLink {
    match kind {
        BinaryKind::Hyprlayer => ToolLink {
            label: "hyprlayer.dev",
            url: "https://hyprlayer.dev",
        },
        BinaryKind::Git => ToolLink {
            label: "git-scm.com",
            url: "https://git-scm.com/downloads",
        },
        BinaryKind::Claude => ToolLink {
            label: "claude.ai",
            url: "https://claude.ai/code",
        },
        BinaryKind::Codex => ToolLink {
            label: "developers.openai.com",
            url: "https://developers.openai.com/codex/cli",
        },
        BinaryKind::Antigravity => ToolLink {
            label: "antigravity.google",
            url: "https://antigravity.google",
        },
        BinaryKind::OpenCode => ToolLink {
            label: "opencode.ai",
            url: "https://opencode.ai",
        },
        BinaryKind::Gh => ToolLink {
            label: "cli.github.com",
            url: "https://cli.github.com",
        },
        BinaryKind::Ollama => ToolLink {
            label: "ollama.com",
            url: "https://ollama.com",
        },
    }
}

pub fn required_clis_ready(status: &SetupStatus) -> bool {
    status.cli.binary.state == BinaryState::Ok
        && status.git.binary.state == BinaryState::Ok
        && !status.cli.update.as_ref().is_some_and(|u| u.required)
}

pub fn agent_files_known(status: &SetupStatus) -> bool {
    status.cli.binary.is_at_least(SETUP_CLI)
}

pub fn cli_ready_for_linking(status: &SetupStatus) -> bool {
    status.cli.binary.state == BinaryState::Ok
        && agent_files_known(status)
        && !status.cli.update.as_ref().is_some_and(|u| u.required)
}

pub fn any_agent_found(status: &SetupStatus) -> bool {
    status
        .agents
        .iter()
        .any(|agent| agent.binary.state != BinaryState::Missing)
}

pub fn has_unsettled_conflicts(status: &SetupStatus) -> bool {
    status.agents_error.is_none()
        && status
            .agents
            .iter()
            .any(|agent| agent.conflicts.iter().any(|c| !c.kept))
}

pub fn all_agents_linked(status: &SetupStatus) -> bool {
    status.agents_error.is_none()
        && !status.agents.is_empty()
        && status.agents.iter().all(|agent| agent.linked)
        && !has_unsettled_conflicts(status)
        && edited_agent_paths(status).is_empty()
}

fn agents_settled_for_setup(status: &SetupStatus) -> bool {
    status.agents_error.is_none()
        && !status.agents.is_empty()
        && !has_unsettled_conflicts(status)
        && (status.agents.iter().all(|agent| agent.linked)
            || !edited_agent_paths(status).is_empty())
}

pub fn step_done(step: SetupStep, status: &SetupStatus) -> bool {
    match step {
        SetupStep::Clis => {
            required_clis_ready(status)
                && any_agent_found(status)
                && (!agent_files_known(status) || agents_settled_for_setup(status))
        }
        SetupStep::Lead => status.lead.chosen && status.lead.needs.is_none(),
        SetupStep::Thoughts => matches!(status.thoughts, ThoughtsStatus::Ready { .. }),
    }
}

pub fn unfinished_steps(status: &SetupStatus) -> Vec<SetupStep> {
    SetupStep::ALL
        .into_iter()
        .filter(|&step| !step_done(step, status))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoOpenConfig {
    Missing,
    Error,
    Ready,
}

#[derive(Clone, Copy, Debug)]
pub enum AutoOpenStatus<'a> {
    Unsupported,
    Unavailable,
    Ready(&'a SetupStatus),
}

pub fn holds_setup_open(status: &SetupStatus) -> bool {
    let clis = !required_clis_ready(status);
    let lead = !status.lead.chosen && status.lead.harness.is_some() && status.lead.needs.is_none();
    let thoughts = matches!(status.thoughts, ThoughtsStatus::Missing);
    clis || lead || thoughts
}

pub fn should_auto_open(
    config: AutoOpenConfig,
    has_projects: bool,
    status: AutoOpenStatus<'_>,
) -> bool {
    if config == AutoOpenConfig::Ready && has_projects {
        return false;
    }
    if config == AutoOpenConfig::Error {
        return false;
    }
    match status {
        AutoOpenStatus::Unsupported => config == AutoOpenConfig::Missing,
        AutoOpenStatus::Unavailable => false,
        AutoOpenStatus::Ready(status) => {
            if matches!(status.thoughts, ThoughtsStatus::ConfigError { .. }) {
                return false;
            }
            if status.has_projects && !matches!(status.thoughts, ThoughtsStatus::Missing) {
                return false;
            }
            holds_setup_open(status)
        }
    }
}

pub fn initial_step(start: SetupStart, status: &SetupStatus) -> Option<SetupStep> {
    match start {
        SetupStart::Rerun => Some(SetupStep::Clis),
        SetupStart::Unfinished => SetupStep::ALL
            .into_iter()
            .find(|&step| !step_done(step, status)),
        SetupStart::At(step) => Some(if required_clis_ready(status) {
            step
        } else {
            SetupStep::Clis
        }),
    }
}

pub fn next_step(
    start: SetupStart,
    current: SetupStep,
    skipped: &[SetupStep],
    status: &SetupStatus,
) -> Option<SetupStep> {
    match start {
        SetupStart::Rerun => current.next(),
        SetupStart::Unfinished => SetupStep::ALL
            .into_iter()
            .find(|&step| step > current && !step_done(step, status) && !skipped.contains(&step)),
        SetupStart::At(target) => {
            if current < target && !skipped.contains(&target) {
                Some(target)
            } else {
                SetupStep::ALL.into_iter().find(|&step| {
                    step > current && !step_done(step, status) && !skipped.contains(&step)
                })
            }
        }
    }
}

pub fn is_last_step(
    start: SetupStart,
    current: SetupStep,
    skipped: &[SetupStep],
    status: &SetupStatus,
) -> bool {
    next_step(start, current, skipped, status).is_none()
}

pub fn show_back(start: SetupStart, current: SetupStep, status: &SetupStatus) -> bool {
    let single_lead = start == SetupStart::Unfinished
        && current == SetupStep::Lead
        && step_done(SetupStep::Clis, status)
        && step_done(SetupStep::Thoughts, status);
    current.prev().is_some() && !single_lead
}

pub fn clis_can_next(status: &SetupStatus, installing: bool, linking: bool) -> bool {
    required_clis_ready(status) && !installing && !linking
}

pub fn lead_need_for(harness: Harness, status: &SetupStatus) -> Option<LeadNeed> {
    let Some(agent) = status.agents.iter().find(|agent| agent.harness == harness) else {
        return Some(LeadNeed::Install);
    };
    lead_need(harness, &agent.binary).or_else(|| {
        (status.lead.harness == Some(harness))
            .then(|| status.lead.needs.clone())
            .flatten()
    })
}

pub fn default_lead_selection(status: &SetupStatus, antigravity_lead: bool) -> Option<Harness> {
    if status.lead.harness == Some(Harness::Antigravity) && !antigravity_lead {
        return None;
    }
    if let Some(harness) = status.lead.harness
        && is_lead_harness(harness, antigravity_lead)
        && status
            .agents
            .iter()
            .any(|a| a.harness == harness && a.binary.state != BinaryState::Missing)
    {
        return Some(harness);
    }
    let harnesses = lead_harnesses(antigravity_lead);
    harnesses
        .iter()
        .copied()
        .find(|&h| lead_need_for(h, status).is_none())
        .or_else(|| {
            harnesses.iter().copied().find(|&h| {
                status
                    .agents
                    .iter()
                    .any(|a| a.harness == h && a.binary.state != BinaryState::Missing)
            })
        })
}

pub fn lead_can_next(
    selected: Option<Harness>,
    status: &SetupStatus,
    busy: bool,
    antigravity_lead: bool,
) -> bool {
    !busy
        && selected.is_some_and(|h| {
            is_lead_harness(h, antigravity_lead) && lead_need_for(h, status).is_none()
        })
}

pub fn lead_show_skip(
    selected: Option<Harness>,
    status: &SetupStatus,
    antigravity_lead: bool,
) -> bool {
    selected
        .is_none_or(|h| !is_lead_harness(h, antigravity_lead) || lead_need_for(h, status).is_some())
}

pub fn default_conflict_action(conflict: &AgentConflict) -> ConflictAction {
    match conflict.kind {
        ConflictKind::Link => ConflictAction::Keep,
        ConflictKind::File | ConflictKind::Folder => ConflictAction::Replace,
    }
}

pub fn unsettled_conflicts(status: &SetupStatus) -> Vec<AgentConflict> {
    if status.agents_error.is_some() {
        return Vec::new();
    }
    let mut by_path = BTreeMap::new();
    for agent in &status.agents {
        for conflict in &agent.conflicts {
            if !conflict.kept {
                by_path
                    .entry(conflict.path.clone())
                    .or_insert_with(|| conflict.clone());
            }
        }
    }
    by_path.into_values().collect()
}

pub fn kept_conflicts(status: &SetupStatus) -> Vec<AgentConflict> {
    if status.agents_error.is_some() {
        return Vec::new();
    }
    let mut by_path = BTreeMap::new();
    for agent in &status.agents {
        for conflict in &agent.conflicts {
            if conflict.kept {
                by_path
                    .entry(conflict.path.clone())
                    .or_insert_with(|| conflict.clone());
            }
        }
    }
    by_path.into_values().collect()
}

pub fn edited_agent_paths(status: &SetupStatus) -> Vec<String> {
    if status.agents_error.is_some() {
        return Vec::new();
    }
    let mut paths: Vec<String> = status
        .agents
        .iter()
        .filter_map(|agent| agent.edited.as_ref())
        .flatten()
        .cloned()
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

pub fn cli_update_command(method: &CliInstallMethod) -> String {
    match method.id {
        CliInstallMethodId::Winget => "winget upgrade BrightBlock.Hyprlayer".into(),
        CliInstallMethodId::Scoop => "scoop update hyprlayer".into(),
        CliInstallMethodId::Homebrew => "brew upgrade brightblock/tap/hyprlayer".into(),
        CliInstallMethodId::Yay => "yay -S --noconfirm hyprlayer-bin".into(),
        CliInstallMethodId::Paru => "paru -S --noconfirm hyprlayer-bin".into(),
        _ => method.command.clone(),
    }
}

pub fn methods_for<'a>(
    kind: BinaryKind,
    cli_methods: &'a [CliInstallMethod],
    tool_methods: &'a [ToolInstallMethods],
    can_install_tools: bool,
) -> &'a [CliInstallMethod] {
    if kind == BinaryKind::Hyprlayer {
        return cli_methods;
    }
    if !can_install_tools {
        return &[];
    }
    tool_methods
        .iter()
        .find(|entry| entry.kind == kind)
        .map(|entry| entry.methods.as_slice())
        .unwrap_or(&[])
}

pub fn first_available_method(
    kind: BinaryKind,
    cli_methods: &[CliInstallMethod],
    tool_methods: &[ToolInstallMethods],
    can_install_tools: bool,
) -> Option<CliInstallMethod> {
    methods_for(kind, cli_methods, tool_methods, can_install_tools)
        .iter()
        .find(|method| method.available)
        .cloned()
}

pub fn agent_has_installer(
    kind: BinaryKind,
    cli_methods: &[CliInstallMethod],
    tool_methods: &[ToolInstallMethods],
    can_install_tools: bool,
) -> bool {
    first_available_method(kind, cli_methods, tool_methods, can_install_tools).is_some()
}

pub fn install_queue(
    method_id: CliInstallMethodId,
    status: &SetupStatus,
    ticked: &[BinaryKind],
    cli_methods: &[CliInstallMethod],
    tool_methods: &[ToolInstallMethods],
    can_install_tools: bool,
) -> Vec<InstallItem> {
    let supports = |kind: BinaryKind| {
        methods_for(kind, cli_methods, tool_methods, can_install_tools)
            .iter()
            .any(|m| m.id == method_id && m.available)
    };
    let mut items = Vec::new();
    if status.cli.binary.state == BinaryState::Missing {
        if supports(BinaryKind::Hyprlayer) {
            items.push(InstallItem::CliInstall);
        }
    } else if status.cli.update.is_some() && supports(BinaryKind::Hyprlayer) {
        items.push(InstallItem::CliUpdate);
    }
    if status.git.binary.state == BinaryState::Missing && supports(BinaryKind::Git) {
        items.push(InstallItem::Tool(BinaryKind::Git));
    }
    for harness in AGENT_ORDER {
        let kind = harness_kind(harness);
        let missing = status
            .agents
            .iter()
            .find(|a| a.harness == harness)
            .is_some_and(|a| a.binary.state == BinaryState::Missing);
        if missing && ticked.contains(&kind) && supports(kind) {
            items.push(InstallItem::Tool(kind));
        }
    }
    items
}

fn fallback_git_manual(cli_methods: &[CliInstallMethod]) -> Vec<ManualRow> {
    let preferred = cli_methods
        .iter()
        .find(|m| m.available)
        .or_else(|| cli_methods.first());
    let Some(method) = preferred else {
        return Vec::new();
    };
    let command = match method.id {
        CliInstallMethodId::Winget => Some("winget install Git.Git"),
        CliInstallMethodId::Scoop => Some("scoop install git"),
        CliInstallMethodId::Homebrew => Some("brew install git"),
        CliInstallMethodId::Yay => Some("yay -S --needed --noconfirm git"),
        CliInstallMethodId::Paru => Some("paru -S --needed --noconfirm git"),
        _ => None,
    };
    command
        .map(|cmd| ManualRow {
            kind: BinaryKind::Git,
            label: tool_name(BinaryKind::Git).into(),
            command: cmd.into(),
            method_id: method.id,
            locate: true,
        })
        .into_iter()
        .collect()
}

fn parse_version_triple(raw: &str) -> Option<[u64; 3]> {
    let mut parts = raw.trim().trim_start_matches('v').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch_part = parts.next().unwrap_or("0");
    let patch_digits: String = patch_part
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let patch = if patch_digits.is_empty() {
        0
    } else {
        patch_digits.parse().ok()?
    };
    Some([major, minor, patch])
}

pub fn cli_update_reached(cli: &ToolStatus, target: &str) -> bool {
    match parse_version_triple(target) {
        Some(min) => cli.binary.is_at_least(min),
        None => cli.binary.state == BinaryState::Ok && cli.update.is_none(),
    }
}

fn manual_rows_for(
    kind: BinaryKind,
    update_cli: bool,
    cli_methods: &[CliInstallMethod],
    tool_methods: &[ToolInstallMethods],
    can_install_tools: bool,
) -> Vec<ManualRow> {
    let methods = methods_for(kind, cli_methods, tool_methods, can_install_tools);
    if methods.is_empty() && kind == BinaryKind::Git && !can_install_tools {
        let fallback = fallback_git_manual(cli_methods);
        if !fallback.is_empty() {
            return fallback;
        }
    }
    let primary = methods
        .iter()
        .find(|m| m.available)
        .or_else(|| methods.first());
    let Some(primary) = primary else {
        if matches!(kind, BinaryKind::Hyprlayer | BinaryKind::Git) {
            return vec![ManualRow {
                kind,
                label: tool_name(kind).into(),
                command: if kind == BinaryKind::Hyprlayer && update_cli {
                    "hyprlayer self-update".into()
                } else {
                    String::new()
                },
                method_id: CliInstallMethodId::Homebrew,
                locate: true,
            }];
        }
        return Vec::new();
    };
    let command = if kind == BinaryKind::Hyprlayer && update_cli {
        if primary.available {
            cli_update_command(primary)
        } else {
            "hyprlayer self-update".into()
        }
    } else {
        primary.command.clone()
    };
    let mut rows = vec![ManualRow {
        kind,
        label: tool_name(kind).into(),
        command,
        method_id: primary.id,
        locate: true,
    }];
    if kind == BinaryKind::Git
        && !primary.available
        && primary.id != CliInstallMethodId::AppleTools
        && let Some(apple) = methods
            .iter()
            .find(|m| m.id == CliInstallMethodId::AppleTools)
    {
        rows.push(ManualRow {
            kind,
            label: "Git, with Apple's command line tools".into(),
            command: apple.command.clone(),
            method_id: apple.id,
            locate: false,
        });
    }
    rows
}

pub fn install_plan(
    status: &SetupStatus,
    ticked: &[BinaryKind],
    cli_methods: &[CliInstallMethod],
    tool_methods: &[ToolInstallMethods],
    can_install_tools: bool,
) -> InstallPlan {
    let cli_missing = status.cli.binary.state == BinaryState::Missing;
    let cli_update = !cli_missing && status.cli.update.is_some();
    let git_missing = status.git.binary.state == BinaryState::Missing;

    let mut required_missing = Vec::new();
    if cli_missing {
        required_missing.push(BinaryKind::Hyprlayer);
    }
    if git_missing && can_install_tools {
        required_missing.push(BinaryKind::Git);
    }

    let supports_all_required = |id: CliInstallMethodId| {
        required_missing.iter().all(|&kind| {
            methods_for(kind, cli_methods, tool_methods, can_install_tools)
                .iter()
                .any(|m| m.id == id && m.available)
        })
    };

    let batch_managers: Vec<CliInstallMethod> = cli_methods
        .iter()
        .filter(|m| m.available && supports_all_required(m.id))
        .cloned()
        .collect();

    let per_tool = if batch_managers.is_empty() {
        required_missing
            .iter()
            .filter_map(|&kind| {
                let avail: Vec<CliInstallMethod> =
                    methods_for(kind, cli_methods, tool_methods, can_install_tools)
                        .iter()
                        .filter(|m| m.available)
                        .cloned()
                        .collect();
                (!avail.is_empty()).then_some((kind, avail))
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut manual = Vec::new();
    if cli_missing || cli_update {
        manual.extend(manual_rows_for(
            BinaryKind::Hyprlayer,
            cli_update,
            cli_methods,
            tool_methods,
            can_install_tools,
        ));
    }
    if git_missing {
        manual.extend(manual_rows_for(
            BinaryKind::Git,
            false,
            cli_methods,
            tool_methods,
            can_install_tools,
        ));
    }
    for harness in AGENT_ORDER {
        let kind = harness_kind(harness);
        let missing = status
            .agents
            .iter()
            .find(|a| a.harness == harness)
            .is_some_and(|a| a.binary.state == BinaryState::Missing);
        if missing && ticked.contains(&kind) {
            manual.extend(manual_rows_for(
                kind,
                false,
                cli_methods,
                tool_methods,
                can_install_tools,
            ));
        }
    }

    let has_ticked_missing = AGENT_ORDER.into_iter().any(|harness| {
        let kind = harness_kind(harness);
        ticked.contains(&kind)
            && status
                .agents
                .iter()
                .find(|a| a.harness == harness)
                .is_some_and(|a| a.binary.state == BinaryState::Missing)
    });
    let update_only = cli_update && !cli_missing && !git_missing && !has_ticked_missing;
    let can_self_update_cli = cli_update && !cli_methods.iter().any(|m| m.available);
    let can_install = batch_managers.iter().any(|m| {
        !install_queue(
            m.id,
            status,
            ticked,
            cli_methods,
            tool_methods,
            can_install_tools,
        )
        .is_empty()
    });

    InstallPlan {
        batch_managers,
        per_tool,
        manual,
        update_only,
        can_install,
        can_self_update_cli,
    }
}
