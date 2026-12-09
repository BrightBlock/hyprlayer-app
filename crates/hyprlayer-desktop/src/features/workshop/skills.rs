//! The skill library (`SkillLibrary.tsx`, `skills.ts`): the list with its filters, updates and
//! restore, beside the detail, the add dialog and the skills.sh browser. Every write goes through
//! the server's skill RPCs (ADR-0010).

mod browse;
mod detail;
mod install;
mod widgets;

#[cfg(test)]
use std::cell::Cell;
use std::collections::BTreeSet;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    div, list, AnyElement, App, AppContext as _, Context, Entity, EventEmitter, IntoElement,
    ListAlignment, ListState, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::WindowExt as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::agents::AgentFile;
use hyprlayer_core::skill_sources::{
    SkillInstallPreview, SkillLockState, SkillLockStatus, SkillRestoreEntry, SkillRestoreOutcome,
    SkillRestoreReport, SkillUpdate,
};
use hyprlayer_core::skills::SkillFile;
use hyprlayer_models::{SkillScope, SkillTarget, StepStatus};
use hyprlayer_proto::WireError;
use hyprlayer_ui::badge::{badge, Tone};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use self::browse::SkillSourceBrowse;
use self::detail::{DetailEvent, SkillDetail};
use self::install::{AddEvent, AddSkill, FlowEvent, InstallFlow, Mode};
use self::widgets::{empty_note, spinner, step_list, step_row};
use super::chrome::{
    empty_state, error_note, frame, list_card_row, list_header, nav_filter_row, nav_group_label,
    text_input, Btn, Card,
};
use super::toast::Toast;
use super::{AgentSkills, Scope, SkillFiles, WorkshopRequest};
use crate::error::UiError;
use crate::features::agents::{is_system, AgentTab};
use crate::format::compact_count;
use crate::list::changed_span;
use crate::query::{fetch, Query};
use crate::services::Services;

/// `SkillFilter`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SkillFilter {
    #[default]
    All,
    Yours,
    Installed,
    Bundle,
    Plugins,
}

impl SkillFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Yours,
        Self::Installed,
        Self::Bundle,
        Self::Plugins,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Yours => "yours",
            Self::Installed => "installed",
            Self::Bundle => "bundle",
            Self::Plugins => "plugins",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Yours => "Yours",
            Self::Installed => "Installed",
            Self::Bundle => "Hyprlayer bundle",
            Self::Plugins => "Plugins",
        }
    }

    pub fn matches(self, s: &SkillFile) -> bool {
        match self {
            Self::All => true,
            Self::Yours => !s.managed && !s.installed && s.source != "plugin",
            Self::Installed => s.installed,
            Self::Bundle => s.managed,
            Self::Plugins => s.source == "plugin",
        }
    }
}

/// `SkillTab`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SkillTab {
    #[default]
    Instructions,
    Files,
}

impl SkillTab {
    pub fn key(self) -> &'static str {
        match self {
            Self::Instructions => "instructions",
            Self::Files => "files",
        }
    }
}

pub const TARGETS: [SkillTarget; 2] = [SkillTarget::Claude, SkillTarget::Agents];

pub fn target_label(t: SkillTarget) -> &'static str {
    match t {
        SkillTarget::Claude => "Claude Code",
        SkillTarget::Agents => "Codex, OpenCode & others",
    }
}

pub fn target_badge(t: SkillTarget) -> &'static str {
    match t {
        SkillTarget::Claude => "Claude Code",
        SkillTarget::Agents => "Codex & others",
    }
}

pub fn scope_key(scope: SkillScope) -> &'static str {
    match scope {
        SkillScope::Project => "project",
        SkillScope::Global => "global",
    }
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn dirname(path: &str) -> &str {
    path.rfind(['/', '\\']).map_or("", |at| &path[..at])
}

/// `skillFolder`: the lock and remove/update key, which the frontmatter name can differ from.
pub fn skill_folder(s: &SkillFile) -> &str {
    basename(&s.dir)
}

pub fn skill_scope(s: &SkillFile) -> SkillScope {
    if s.source == "project" {
        SkillScope::Project
    } else {
        SkillScope::Global
    }
}

/// `skillSourceLabel`: bundle skills live under the user root, so `managed` wins over `source`.
pub fn source_label(s: &SkillFile) -> String {
    match s.source.as_str() {
        _ if s.managed => "Hyprlayer".into(),
        "project" => "Project".into(),
        "user" => "Personal".into(),
        _ => s.plugin.clone().unwrap_or_else(|| "Plugin".into()),
    }
}

/// `skillLocation`.
pub fn location(s: &SkillFile, project_name: Option<&str>) -> String {
    let dir = basename(&s.dir);
    let root = if basename(dirname(dirname(&s.dir))) == ".agents" {
        ".agents/skills"
    } else {
        ".claude/skills"
    };
    match s.source.as_str() {
        "project" => format!("{}/{root}/{dir}", project_name.unwrap_or("project")),
        // A CLAUDE_CONFIG_DIR user root shows its real path.
        "user" => {
            let claude_root =
                s.dir.contains("/.claude/skills/") || s.dir.contains("\\.claude\\skills\\");
            if root == ".agents/skills" || claude_root {
                format!("~/{root}/{dir}")
            } else {
                s.dir.clone()
            }
        }
        _ => format!("{} · skills/{dir}", s.plugin.as_deref().unwrap_or("plugin")),
    }
}

pub fn origin_line(s: &SkillFile) -> Option<String> {
    s.origin
        .as_ref()
        .map(|o| format!("{}@{} · {}", o.repo, o.git_ref, short_sha(&o.commit)))
}

pub fn source_line(p: &SkillInstallPreview) -> String {
    let path = if p.path.is_empty() {
        String::new()
    } else {
        format!(" · {}", p.path)
    };
    let base = format!("{}@{}{path} · {}", p.repo, p.git_ref, short_sha(&p.commit));
    match &p.fetched_from {
        Some(from) => format!("{base} · via {from}"),
        None => base,
    }
}

pub fn attached_agents<'a>(skill: &SkillFile, agents: &'a [AgentFile]) -> Vec<&'a AgentFile> {
    agents
        .iter()
        .filter(|a| a.skills.contains(&skill.agent_ref))
        .collect()
}

/// Anthropic's guidance keeps a SKILL.md body under 5k tokens; ~4 chars per token.
const SKILL_TOKEN_BUDGET: f64 = 5000.0;

pub fn token_line(s: &SkillFile) -> String {
    format!(
        "~{} / {} tokens",
        compact_count(s.chars as f64 / 4.0),
        compact_count(SKILL_TOKEN_BUDGET)
    )
}

pub fn skill_meta(s: &SkillFile) -> String {
    format!(
        "SKILL.md {} · {} · /{}",
        format_bytes(s.bytes),
        plural(s.assets.len(), "file"),
        s.slash_name
    )
}

/// `skillBody`: the frontmatter shows as fields, so the Instructions tab shows what follows it.
pub fn skill_body(text: &str) -> &str {
    text.strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
        .and_then(|rest| {
            rest.match_indices("\n---").find_map(|(at, _)| {
                let tail = rest[at + 4..].trim_start_matches([' ', '\t']);
                match tail {
                    "" => Some(tail),
                    _ => tail
                        .strip_prefix("\r\n")
                        .or_else(|| tail.strip_prefix('\n')),
                }
            })
        })
        .unwrap_or(text)
}

pub fn frontmatter_value<'a>(s: &'a SkillFile, key: &str) -> Option<&'a str> {
    s.frontmatter
        .iter()
        .find(|f| f.key == key)
        .map(|f| f.value.trim())
        .filter(|v| !v.is_empty())
}

/// Core's display value: a YAML list arrives as JSON, a scalar as "a, b".
pub fn preapproved_tools(s: &SkillFile) -> Vec<String> {
    let Some(raw) = frontmatter_value(s, "allowed-tools") else {
        return Vec::new();
    };
    let list = raw
        .starts_with('[')
        .then(|| serde_json::from_str::<Value>(raw).ok())
        .flatten();
    match list {
        Some(Value::Array(list)) => list
            .iter()
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .filter(|s| !s.is_empty())
            .collect(),
        _ => raw
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
    }
}

pub struct FileRow {
    pub path: String,
    pub name: String,
    pub depth: usize,
    pub dir: bool,
    pub bytes: Option<f64>,
}

/// `skillFileRows`: SKILL.md, then each asset under its folders.
pub fn file_rows(s: &SkillFile) -> Vec<FileRow> {
    let skill_md = FileRow {
        path: "SKILL.md".into(),
        name: "SKILL.md".into(),
        depth: 0,
        dir: false,
        bytes: Some(s.bytes),
    };
    let assets = s.assets.iter().flat_map(|asset| {
        let parts: Vec<&str> = asset.rel_path.split('/').collect();
        let depth = parts.len().saturating_sub(1);
        let file = FileRow {
            path: asset.rel_path.clone(),
            name: parts.last().copied().unwrap_or_default().to_string(),
            depth,
            dir: false,
            bytes: Some(asset.bytes),
        };
        (0..depth)
            .map(move |i| FileRow {
                path: parts[..=i].join("/"),
                name: parts[i].to_string(),
                depth: i,
                dir: true,
                bytes: None,
            })
            .chain(std::iter::once(file))
    });
    let mut seen = BTreeSet::new();
    std::iter::once(skill_md)
        .chain(assets)
        .filter(|row| !row.dir || seen.insert(row.path.clone()))
        .collect()
}

pub const MAX_SKILL_ASSETS: usize = 200;

pub fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

pub fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// `formatBytes`: decimal units, as Finder reports sizes.
pub fn format_bytes(bytes: f64) -> String {
    const UNITS: [(f64, &str, usize); 4] = [
        (1e12, "TB", 1),
        (1e9, "GB", 1),
        (1e6, "MB", 0),
        (1e3, "KB", 0),
    ];
    if !bytes.is_finite() || bytes < 1e3 {
        return format!("{} B", bytes.max(0.0).round() as u64);
    }
    let at = UNITS.iter().position(|u| bytes >= u.0).unwrap_or(3);
    let rounded = |i: usize| {
        let (size, _, digits) = UNITS[i];
        format!("{:.*}", digits, bytes / size)
    };
    let unit = if at > 0 && rounded(at).parse::<f64>().unwrap_or(0.0) >= 1000.0 {
        at - 1
    } else {
        at
    };
    format!("{} {}", rounded(unit), UNITS[unit].1)
}

/// `n.toLocaleString()` in en-US.
pub fn grouped(n: f64) -> String {
    let digits = (n.max(0.0).round() as u64).to_string();
    digits
        .chars()
        .enumerate()
        .flat_map(|(i, c)| {
            let comma = i > 0 && (digits.len() - i).is_multiple_of(3);
            comma.then_some(',').into_iter().chain([c])
        })
        .collect()
}

/// `formatElapsed`.
pub fn format_elapsed(ms: f64) -> String {
    let total = ms.max(0.0) / 1000.0;
    let minutes = (total / 60.0).floor() as u64;
    if total < 60.0 {
        format!("{total:.1}s")
    } else if minutes < 60 {
        format!("{minutes}m {:02}s", (total % 60.0).floor() as u64)
    } else {
        format!("{}h {:02}m", minutes / 60, minutes % 60)
    }
}

/// `formatRelativeTime`.
pub fn relative_time(epoch_ms: f64, now_ms: f64) -> String {
    let seconds = ((now_ms - epoch_ms) / 1000.0).floor().max(0.0) as u64;
    if seconds < 10 {
        return "just now".into();
    }
    if seconds < 60 {
        return format!("{seconds}s ago");
    }
    let minutes = seconds / 60;
    let token = if minutes < 60 {
        format!("{minutes}m")
    } else if minutes / 60 < 24 {
        format!("{}h", minutes / 60)
    } else {
        let days = minutes / 60 / 24;
        if days < 7 {
            format!("{days}d")
        } else if days / 7 < 5 {
            format!("{}w", days / 7)
        } else if days < 365 {
            format!("{}mo", days / 30)
        } else {
            format!("{}y", days / 365)
        }
    };
    format!("{token} ago")
}

/// `Services::call`, landing with the window, for completions that open a dialog or a toast.
pub(super) fn call_in<V: 'static, T: Send + 'static, Fut>(
    services: &Services,
    call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
    done: impl FnOnce(&mut V, Result<T, UiError>, &mut Window, &mut Context<V>) + 'static,
    window: &mut Window,
    cx: &mut Context<V>,
) where
    Fut: Future<Output = Result<T, WireError>> + Send + 'static,
{
    let client = services.connection.read(cx).client();
    let landed = services.io.spawn(async move {
        match client {
            Some(client) => call(client).await.map_err(UiError::from),
            None => Err(UiError::disconnected()),
        }
    });
    cx.spawn_in(window, async move |this, cx| {
        let result = landed.await.unwrap_or_else(|_| Err(UiError::cancelled()));
        let _ = this.update_in(cx, |this, window, cx| done(this, result, window, cx));
    })
    .detach();
}

pub type Locks = Entity<Query<Option<String>, Vec<SkillLockStatus>>>;

/// Ticks after every skill write, for views that drop what a write made stale.
pub struct Written;

/// `invalidateSkills`: no runtime event names a skill write, so the writer re-reads these.
#[derive(Clone)]
pub struct Refresh {
    pub skills: SkillFiles,
    pub agent_skills: AgentSkills,
    pub locks: Locks,
    pub written: Entity<Written>,
    pub toast: Entity<Toast>,
}

impl Refresh {
    pub fn after_write(&self, cx: &mut App) {
        self.skills.update(cx, |q, cx| q.invalidate(cx));
        self.agent_skills.update(cx, |q, cx| q.invalidate(cx));
        self.locks.update(cx, |q, cx| q.invalidate(cx));
        self.written.update(cx, |_, cx| cx.notify());
    }

    pub fn toast(&self, title: &str, detail: &str, cx: &mut App) {
        let (title, detail) = (title.to_string(), detail.to_string());
        self.toast
            .update(cx, |t, cx| t.show(title, detail, false, cx));
    }
}

/// The page's project and its name, for copy that names it.
#[derive(Clone, Debug, Default)]
pub struct Place {
    pub project: Option<String>,
    pub name: Option<String>,
}

fn place(services: &Services, project: Option<String>, cx: &App) -> Place {
    let name = project.as_ref().and_then(|path| {
        let bootstrap = services.settings.read(cx).bootstrap.read(cx);
        bootstrap
            .last()?
            .projects
            .iter()
            .find(|p| &p.path == path)
            .map(|p| p.mapped_name.clone())
    });
    Place { project, name }
}

/// `useSkillUpdates`: a network check that runs only when asked.
enum Updates {
    Unchecked,
    Checking,
    Checked(Vec<SkillUpdate>),
    Failed(UiError),
}

/// An update or restore whose content changed, waiting on approval (`SkillReviewDialog`).
struct Review {
    rest: Vec<SkillUpdate>,
    restore_key: Option<String>,
    flow: Entity<InstallFlow>,
    _events: Subscription,
}

/// `Restore skills`' reports, and which needs-approval entries were approved since.
struct Restore {
    reports: Vec<SkillRestoreReport>,
    approved: BTreeSet<String>,
}

fn update_key(scope: SkillScope, name: &str) -> String {
    format!("{}:{name}", scope_key(scope))
}

fn restore_label(outcome: SkillRestoreOutcome) -> &'static str {
    match outcome {
        SkillRestoreOutcome::Ok => "in place",
        SkillRestoreOutcome::Relinked => "relinked",
        SkillRestoreOutcome::Refetched => "refetched",
        SkillRestoreOutcome::NeedsApproval => "needs approval",
        SkillRestoreOutcome::Skipped => "skipped",
        SkillRestoreOutcome::Failed => "failed",
    }
}

pub struct SkillLibrary {
    pub services: Services,
    pub scope: Scope,
    place: Place,
    refresh: Refresh,
    locks: Locks,
    filter: SkillFilter,
    browse: Option<Entity<SkillSourceBrowse>>,
    selected: Option<String>,
    tab: SkillTab,
    detail: Option<(Entity<SkillDetail>, Subscription)>,
    search: Entity<InputState>,
    updates: Updates,
    updating: bool,
    restoring: bool,
    /// Bumped per restore and scope change, so only the newest restore's result lands.
    restore_run: u64,
    error: Option<UiError>,
    /// A just-added skill, selected once the re-read list has its row.
    added: Option<(String, SkillScope)>,
    add: Option<WeakEntity<AddSkill>>,
    review: Option<Review>,
    restore: Option<Restore>,
    /// `skillDetailWide`, shared by every detail; not persisted.
    wide: Entity<bool>,
    list_state: ListState,
    list_keys: Vec<String>,
    #[cfg(test)]
    built_rows: Rc<Cell<usize>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<WorkshopRequest> for SkillLibrary {}

fn read_locks<V: 'static>(
    services: &Services,
    project: Option<String>,
    cx: &mut Context<V>,
) -> Locks {
    services.query(
        project,
        &[],
        fetch(|c: Arc<RpcClient>, p: Option<String>| async move { c.list_skill_locks(p).await }),
        cx,
    )
}

impl SkillLibrary {
    pub fn new(
        services: Services,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter…"));
        let locks = read_locks(&services, scope.project.clone(), cx);
        let written = cx.new(|_| Written);
        let refresh = Refresh {
            skills: scope.skills.clone(),
            agent_skills: scope.agent_skills.clone(),
            locks: locks.clone(),
            written: written.clone(),
            toast: scope.toast.clone(),
        };
        let wide = cx.new(|_| true);
        let subscriptions = vec![
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            // Disabled in the webview, so a reset drops stale "Update" badges until re-checked.
            cx.observe(&written, |this, _, cx| {
                this.updates = Updates::Unchecked;
                cx.notify();
            }),
            cx.observe(&scope.skills, |this, _, cx| this.select_added(cx)),
            cx.observe(&locks, |_, _, cx| cx.notify()),
            cx.observe(&scope.agents, |_, _, cx| cx.notify()),
        ];
        Self {
            place: place(&services, scope.project.clone(), cx),
            services,
            scope,
            refresh,
            locks,
            filter: SkillFilter::All,
            browse: None,
            selected: None,
            tab: SkillTab::Instructions,
            detail: None,
            search,
            updates: Updates::Unchecked,
            updating: false,
            restoring: false,
            restore_run: 0,
            error: None,
            added: None,
            add: None,
            review: None,
            restore: None,
            wide,
            list_state: ListState::new(0, ListAlignment::Top, gpui::px(200.0)),
            list_keys: Vec::new(),
            #[cfg(test)]
            built_rows: Rc::default(),
            _subscriptions: subscriptions,
        }
    }

    /// The scope changed: `onProject` clears the selected skill and its tab.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.locks = read_locks(&self.services, scope.project.clone(), cx);
        self.refresh.skills = scope.skills.clone();
        self.refresh.agent_skills = scope.agent_skills.clone();
        self.refresh.locks = self.locks.clone();
        self.place = place(&self.services, scope.project.clone(), cx);
        self._subscriptions.truncate(2);
        self._subscriptions.extend([
            cx.observe(&scope.skills, |this, _, cx| this.select_added(cx)),
            cx.observe(&self.locks, |_, _, cx| cx.notify()),
            cx.observe(&scope.agents, |_, _, cx| cx.notify()),
        ]);
        self.scope = scope;
        self.updates = Updates::Unchecked;
        // A queue or restore for the old scope drops its result, so nothing would clear these.
        self.updating = false;
        self.restoring = false;
        self.restore_run += 1;
        self.error = None;
        self.select(None, cx);
        if let Some(browse) = &self.browse {
            let (place, refresh) = (self.place.clone(), self.refresh.clone());
            browse.update(cx, |b, cx| b.set_place(place, refresh, cx));
        }
    }

    fn skills<'a>(&self, cx: &'a App) -> Option<&'a Vec<SkillFile>> {
        self.scope.skills.read(cx).last()
    }

    fn agents<'a>(&self, cx: &'a App) -> &'a [AgentFile] {
        self.scope
            .agents
            .read(cx)
            .last()
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn visible<'a>(&self, all: &'a [SkillFile], cx: &App) -> Vec<&'a SkillFile> {
        let q = self.search.read(cx).value().trim().to_lowercase();
        all.iter()
            .filter(|s| self.filter.matches(s))
            .filter(|s| {
                q.is_empty()
                    || s.name.to_lowercase().contains(&q)
                    || s.description.to_lowercase().contains(&q)
            })
            .collect()
    }

    fn outdated(&self) -> Vec<SkillUpdate> {
        match &self.updates {
            Updates::Checked(all) => all.iter().filter(|u| u.update_available).cloned().collect(),
            _ => Vec::new(),
        }
    }

    fn has_update(&self, s: &SkillFile) -> bool {
        let key = update_key(skill_scope(s), skill_folder(s));
        s.installed
            && self
                .outdated()
                .iter()
                .any(|u| update_key(u.scope, &u.name) == key)
    }

    /// One review at a time, as the webview's review dialog is modal over the queue and the detail.
    fn reviewing(&self) -> bool {
        self.updating || self.review.is_some()
    }

    fn needs_restore(&self, cx: &App) -> bool {
        self.locks
            .read(cx)
            .last()
            .is_some_and(|l| l.iter().any(|l| l.state != SkillLockState::Ok))
    }

    /// `onSelect`: a new skill opens on its last tab, none clears it.
    /// Escape closes the detail's More menu; false when it wasn't open.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        self.detail
            .as_ref()
            .is_some_and(|(detail, _)| detail.update(cx, |d, cx| d.dismiss(cx)))
    }

    fn select(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if path.is_none() {
            self.tab = SkillTab::Instructions;
        }
        if path != self.selected {
            self.detail = None;
        }
        self.selected = path;
        cx.notify();
    }

    fn set_filter(&mut self, filter: SkillFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.browse = None;
        cx.notify();
    }

    /// `onView("skills.sh")`, which also clears the selected skill.
    fn open_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browse.is_some() {
            return;
        }
        let (services, place, refresh, wide) = (
            self.services.clone(),
            self.place.clone(),
            self.refresh.clone(),
            self.wide.clone(),
        );
        self.browse =
            Some(cx.new(|cx| SkillSourceBrowse::new(services, place, refresh, wide, window, cx)));
        self.select(None, cx);
    }

    fn select_added(&mut self, cx: &mut Context<Self>) {
        let Some((folder, scope)) = self.added.clone() else {
            cx.notify();
            return;
        };
        let row = self.skills(cx).and_then(|all| {
            all.iter()
                .find(|s| skill_folder(s) == folder && skill_scope(s) == scope)
                .map(|s| s.path.clone())
        });
        if let Some(path) = row {
            self.added = None;
            self.select(Some(path), cx);
        }
        cx.notify();
    }

    /// The selected skill's detail, built when it first shows.
    fn detail(
        &mut self,
        skill: &SkillFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SkillDetail> {
        if let Some((detail, _)) = &self.detail {
            return detail.clone();
        }
        let (services, place, refresh, wide, tab) = (
            self.services.clone(),
            self.place.clone(),
            self.refresh.clone(),
            self.wide.clone(),
            self.tab,
        );
        let skill = skill.clone();
        let detail =
            cx.new(|cx| SkillDetail::new(services, place, refresh, wide, skill, tab, window, cx));
        let events = cx.subscribe_in(
            &detail,
            window,
            |this, _, event: &DetailEvent, window, cx| match event {
                DetailEvent::Tab(tab) => {
                    this.tab = *tab;
                    cx.notify();
                }
                DetailEvent::Removed => this.select(None, cx),
                DetailEvent::OpenAgent(path, tab) => cx.emit(WorkshopRequest::OpenAgent {
                    path: path.clone(),
                    tab: *tab,
                }),
                DetailEvent::Review(preview, scope) => {
                    if !this.reviewing() {
                        this.open_review((**preview).clone(), *scope, Vec::new(), None, window, cx)
                    }
                }
            },
        );
        self.detail = Some((detail.clone(), events));
        detail
    }

    /// "Add skill": `AddSkillDialog`.
    pub fn open_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let add = {
            let (services, place, refresh) = (
                self.services.clone(),
                self.place.clone(),
                self.refresh.clone(),
            );
            cx.new(|cx| AddSkill::new(services, place, refresh, window, cx))
        };
        cx.subscribe(&add, |this, _, event: &AddEvent, cx| match event {
            AddEvent::Done { folder, scope } => {
                this.added = Some((folder.clone(), *scope));
                this.select_added(cx);
            }
        })
        .detach();
        self.add = Some(add.downgrade());
        install::open_add_dialog(add, window, cx);
        cx.notify();
    }

    /// "Check for updates".
    fn check_updates(&mut self, cx: &mut Context<Self>) {
        if matches!(self.updates, Updates::Checking) {
            return;
        }
        self.updates = Updates::Checking;
        cx.notify();
        let project = self.scope.project.clone();
        let asked = project.clone();
        self.services.call(
            move |c| async move { c.check_skill_updates(project).await },
            move |this: &mut Self, result, cx| {
                if this.scope.project != asked || !matches!(this.updates, Updates::Checking) {
                    return;
                }
                this.updates = match result {
                    Ok(all) => Updates::Checked(all),
                    Err(e) => Updates::Failed(e),
                };
                cx.notify();
            },
            cx,
        );
    }

    /// `runUpdates`: an update whose content didn't change applies silently; any change stops for approval.
    fn run_updates(
        &mut self,
        mut queue: Vec<SkillUpdate>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if queue.is_empty() {
            self.updating = false;
            cx.notify();
            return;
        }
        self.updating = true;
        self.error = None;
        cx.notify();
        let next = queue.remove(0);
        let (project, scope, name) = (self.scope.project.clone(), next.scope, next.name.clone());
        let asked = project.clone();
        call_in(
            &self.services,
            move |c| async move { c.preview_skill_update(project, scope, name).await },
            move |this: &mut Self, result, window, cx| {
                if this.scope.project != asked {
                    return;
                }
                match result {
                    Ok(preview) => {
                        let unchanged = preview.changes.as_ref().is_some_and(|c| {
                            c.added.is_empty() && c.removed.is_empty() && c.changed.is_empty()
                        });
                        if unchanged {
                            this.apply_silently(preview, scope, queue, window, cx);
                        } else {
                            this.updating = false;
                            this.open_review(preview, scope, queue, None, window, cx);
                        }
                    }
                    Err(e) => {
                        this.updating = false;
                        this.error = Some(e);
                        cx.notify();
                    }
                }
            },
            window,
            cx,
        );
    }

    fn apply_silently(
        &mut self,
        preview: SkillInstallPreview,
        scope: SkillScope,
        queue: Vec<SkillUpdate>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.scope.project.clone();
        let asked = project.clone();
        call_in(
            &self.services,
            move |c| async move {
                c.install_skill(project, preview.token, scope, Vec::new())
                    .await
            },
            move |this: &mut Self, result, window, cx| {
                this.refresh.after_write(cx);
                if this.scope.project != asked {
                    return;
                }
                match result {
                    Ok(_) => this.run_updates(queue, window, cx),
                    Err(e) => {
                        this.updating = false;
                        this.error = Some(e);
                        cx.notify();
                    }
                }
            },
            window,
            cx,
        );
    }

    fn open_review(
        &mut self,
        preview: SkillInstallPreview,
        scope: SkillScope,
        rest: Vec<SkillUpdate>,
        restore_key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let restoring = restore_key.is_some();
        let flow = {
            let (services, place, refresh) = (
                self.services.clone(),
                self.place.clone(),
                self.refresh.clone(),
            );
            cx.new(|cx| {
                InstallFlow::new(
                    services,
                    place,
                    refresh,
                    preview,
                    Mode::Replace { scope, restoring },
                    cx,
                )
            })
        };
        let events =
            cx.subscribe_in(
                &flow,
                window,
                |this, _, event: &FlowEvent, window, cx| match event {
                    FlowEvent::Installed => cx.notify(),
                    FlowEvent::PreviewAgain => {
                        this.review = None;
                        window.close_dialog(cx);
                        cx.notify();
                    }
                },
            );
        self.review = Some(Review {
            rest,
            restore_key,
            flow: flow.clone(),
            _events: events,
        });
        let library = cx.entity().downgrade();
        install::open_review_dialog(flow, library, window, cx);
        cx.notify();
    }

    /// `finishReview`: a done review marks its restore entry approved and runs the rest of the queue.
    pub(super) fn end_review(&mut self, done: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.review.take() else {
            return;
        };
        if !done {
            cx.notify();
            return;
        }
        if let (Some(key), Some(restore)) = (review.restore_key, self.restore.as_mut()) {
            restore.approved.insert(key);
        }
        if !review.rest.is_empty() {
            self.run_updates(review.rest, window, cx);
        }
        cx.notify();
    }

    /// `runRestore`: each scope with a lock entry out of place, one after another.
    fn run_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.restoring {
            return;
        }
        let mut seen = BTreeSet::new();
        let scopes: Vec<SkillScope> = self
            .locks
            .read(cx)
            .last()
            .into_iter()
            .flatten()
            .filter(|l| l.state != SkillLockState::Ok && seen.insert(l.scope))
            .map(|l| l.scope)
            .collect();
        self.restoring = true;
        self.restore_run += 1;
        self.error = None;
        cx.notify();
        let (project, run) = (self.scope.project.clone(), self.restore_run);
        call_in(
            &self.services,
            move |c| async move {
                let mut out = Vec::new();
                for scope in scopes {
                    out.push(c.restore_skills(project.clone(), scope).await?);
                }
                Ok(out)
            },
            move |this: &mut Self, result, window, cx| {
                this.refresh.after_write(cx);
                if run != this.restore_run {
                    return;
                }
                this.restoring = false;
                match result {
                    Ok(reports) => {
                        this.restore = Some(Restore {
                            reports,
                            approved: BTreeSet::new(),
                        });
                        open_restore_dialog(cx.entity(), window, cx);
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    /// `WorkshopNav`'s `action` slot.
    pub fn nav_action(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        Some(
            div()
                .w_full()
                .flex()
                .child(
                    Btn::new("skills-add", "Add skill")
                        .primary()
                        .render(
                            cx.listener(|this, _, window, cx| this.open_add(window, cx)),
                            cx,
                        )
                        .flex_1()
                        .justify_center(),
                )
                .into_any_element(),
        )
    }

    /// `WorkshopNav`'s `filters` slot: Source and Browse.
    pub fn nav_filters(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let browsing = self.browse.is_some();
        let all: Vec<SkillFile> = self.skills(cx).cloned().unwrap_or_default();
        let sources: Vec<AnyElement> = SkillFilter::ALL
            .into_iter()
            .map(|f| {
                let id = format!("skills-filter:{}", f.key());
                let n = all.iter().filter(|s| f.matches(s)).count();
                tracked(
                    id.clone(),
                    nav_filter_row(
                        SharedString::from(id),
                        f.label(),
                        Some(n),
                        None,
                        !browsing && self.filter == f,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.set_filter(f, cx))),
                )
                .into_any_element()
            })
            .collect();
        let browse = tracked(
            "skills-browse",
            nav_filter_row("skills-browse", "skills.sh", None, None, browsing, cx)
                .on_click(cx.listener(|this, _, window, cx| this.open_browse(window, cx))),
        );
        Some(
            div()
                .flex()
                .flex_col()
                .gap(zpx(16.0))
                .child(
                    div()
                        .child(nav_group_label("Source", None, cx))
                        .child(div().flex().flex_col().gap(zpx(2.0)).children(sources)),
                )
                .child(
                    div()
                        .child(nav_group_label("Browse", None, cx))
                        .child(div().flex().flex_col().gap(zpx(2.0)).child(browse)),
                )
                .into_any_element(),
        )
    }

    fn render_list(
        &mut self,
        all: &[SkillFile],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let visible: Vec<SkillFile> = self.visible(all, cx).into_iter().cloned().collect();
        let has_installed = all.iter().any(|s| s.installed);
        let outdated = self.outdated();
        let checking = matches!(self.updates, Updates::Checking);
        let actions: Vec<AnyElement> = [
            has_installed.then(|| {
                Btn::new("skills-check-updates", "Check for updates")
                    .small()
                    .busy(checking)
                    .render(cx.listener(|this, _, _, cx| this.check_updates(cx)), cx)
                    .into_any_element()
            }),
            (has_installed && !outdated.is_empty()).then(|| {
                Btn::new("skills-update-all", "Update all")
                    .small()
                    .busy(self.updating)
                    .render(
                        cx.listener(|this, _, window, cx| {
                            if this.reviewing() {
                                return;
                            }
                            let queue = this.outdated();
                            this.run_updates(queue, window, cx)
                        }),
                        cx,
                    )
                    .into_any_element()
            }),
            self.needs_restore(cx).then(|| {
                Btn::new("skills-restore", "Restore")
                    .small()
                    .busy(self.restoring)
                    .render(
                        cx.listener(|this, _, window, cx| this.run_restore(window, cx)),
                        cx,
                    )
                    .into_any_element()
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        let header = list_header(
            format!(
                "{} · {}",
                self.filter.label(),
                plural(visible.len(), "skill")
            ),
            (!actions.is_empty()).then(|| {
                div()
                    .flex()
                    .gap(zpx(2.0))
                    .children(actions)
                    .into_any_element()
            }),
            cx,
        );
        let list_error = self.scope.skills.read(cx).error().cloned();
        let updates_error = match &self.updates {
            Updates::Failed(e) => Some(e.clone()),
            _ => None,
        };
        let own_error = self.error.clone();
        let empty = visible.is_empty()
            && self.scope.skills.read(cx).error().is_none()
            && self.scope.skills.read(cx).settled();
        let query = self.search.read(cx).value().trim().to_string();
        let _ = window;

        enum SkillItem {
            ListError(UiError),
            UpdatesError(UiError),
            OwnError(UiError),
            Skill(usize),
            Empty(String),
        }

        let mut items: Vec<SkillItem> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        if let Some(e) = list_error {
            keys.push(format!("err:list:{}", e.message));
            items.push(SkillItem::ListError(e));
        }
        if let Some(e) = updates_error {
            keys.push(format!("err:updates:{}", e.message));
            items.push(SkillItem::UpdatesError(e));
        }
        if let Some(e) = own_error {
            keys.push(format!("err:own:{}", e.message));
            items.push(SkillItem::OwnError(e));
        }
        for (i, s) in visible.iter().enumerate() {
            keys.push(format!(
                "s:{}:{}:{}",
                s.path,
                s.description.len(),
                s.targets.len()
            ));
            items.push(SkillItem::Skill(i));
        }
        if empty {
            let msg = if query.is_empty() {
                "No skills".to_string()
            } else {
                format!("No skills match “{query}”")
            };
            keys.push(format!("empty:{msg}"));
            items.push(SkillItem::Empty(msg));
        }
        if let Some((range, count)) = changed_span(&self.list_keys, &keys) {
            self.list_state.splice(range, count);
            self.list_keys = keys;
        }
        let items = Rc::new(items);
        let visible = Rc::new(visible);
        let weak = cx.weak_entity();
        #[cfg(test)]
        let built = self.built_rows.clone();
        let scroller = list(self.list_state.clone(), move |ix, _window, cx| {
            let Some(item) = items.get(ix) else {
                return div().into_any_element();
            };
            #[cfg(test)]
            built.set(built.get() + 1);
            let child = match item {
                SkillItem::ListError(e) => error_note("skills-list-error", e, None, cx),
                SkillItem::UpdatesError(e) => error_note("skills-updates-error", e, None, cx),
                SkillItem::OwnError(e) => {
                    let dismiss_weak = weak.clone();
                    let dismiss = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        let _ = dismiss_weak.update(cx, |this, cx| {
                            this.error = None;
                            cx.notify();
                        });
                    };
                    error_note("skills-error", e, Some(Box::new(dismiss)), cx)
                }
                SkillItem::Skill(idx) => {
                    let (Some(lib), Some(s)) = (weak.upgrade(), visible.get(*idx)) else {
                        return div().into_any_element();
                    };
                    lib.read(cx).render_row(s, &weak, cx)
                }
                SkillItem::Empty(msg) => empty_note(msg.clone(), cx).into_any_element(),
            };
            div().pb(zpx(2.0)).child(child).into_any_element()
        })
        .flex_1()
        .min_h_0()
        .px(zpx(8.0))
        .pt(zpx(8.0))
        .pb(zpx(12.0));

        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .flex_none()
                    .border_b_1()
                    .border_color(t.edge)
                    .p(zpx(12.0))
                    .child(tracked(
                        "skills-search",
                        div().relative().child(text_input(&self.search, cx)),
                    )),
            )
            .child(scroller)
            .into_any_element()
    }

    fn render_row(&self, s: &SkillFile, weak: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let id = format!("skill-row:{}", s.path);
        let targets = s.installed.then_some(&s.targets).into_iter().flatten();
        let badges = std::iter::once(badge(source_label(s), Tone::Dim, cx))
            .chain(s.user_only.then(|| badge("User-only", Tone::Dim, cx)))
            .chain(targets.map(|t| badge(target_badge(*t), Tone::Dim, cx)))
            .chain(
                self.has_update(s)
                    .then(|| badge("Update", Tone::Accent, cx)),
            );
        let card = Card {
            title: s.name.clone().into(),
            badges: Some(
                div()
                    .flex()
                    .gap(zpx(4.0))
                    .children(badges)
                    .into_any_element(),
            ),
            description: (!s.description.is_empty()).then(|| s.description.clone().into()),
            meta: Some(
                div()
                    .child(origin_line(s).unwrap_or_else(|| skill_meta(s)))
                    .into_any_element(),
            ),
            ..Default::default()
        };
        let path = s.path.clone();
        let weak = weak.clone();
        tracked(
            id.clone(),
            list_card_row(
                SharedString::from(id),
                card,
                self.selected.as_deref() == Some(&s.path),
                cx,
            )
            .on_click(move |_, _, cx| {
                let _ = weak.update(cx, |this, cx| this.select(Some(path.clone()), cx));
            }),
        )
        .into_any_element()
    }

    pub fn dump(&self, cx: &App) -> Value {
        let detail = self.detail.as_ref().map(|(d, _)| d.read(cx).dump(cx));
        let updates = match &self.updates {
            Updates::Unchecked => Value::Null,
            Updates::Checking => json!({ "checking": true }),
            Updates::Checked(all) => json!({
                "outdated": all.iter().filter(|u| u.update_available).map(|u| update_key(u.scope, &u.name)).collect::<Vec<_>>(),
            }),
            Updates::Failed(e) => json!({ "error": e.message }),
        };
        let restore = self.restore.as_ref().map(|r| {
            json!({
                "reports": r.reports.iter().map(|rep| json!({
                    "scope": scope_key(rep.scope),
                    "entries": rep.entries.iter().map(|e| json!({ "name": e.name, "outcome": restore_label(e.outcome) })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
                "approved": r.approved,
            })
        });
        json!({
            "kind": "skills",
            "project": self.scope.project,
            "filter": self.filter.key(),
            "browsing": self.browse.is_some(),
            "selected": self.selected,
            "tab": self.tab.key(),
            "updates": updates,
            "updating": self.updating,
            "restoring": self.restoring,
            "error": self.error.as_ref().map(|e| &e.message),
            "detail": detail,
            "add": self.add.as_ref().and_then(|a| a.upgrade()).map(|a| a.read(cx).dump(cx)),
            "review": self.review.as_ref().map(|r| r.flow.read(cx).dump(cx)),
            "restore": restore,
            "browse": self.browse.as_ref().map(|b| b.read(cx).dump(cx)),
        })
    }
}

/// `RestoreRows` per scope report, inside the `Restore skills` dialog.
fn restore_body(library: &Entity<SkillLibrary>, cx: &App) -> AnyElement {
    let l = library.read(cx);
    let Some(restore) = &l.restore else {
        return div().into_any_element();
    };
    let t = tokens(cx);
    let sections = restore.reports.iter().map(|report| {
        let rows = report.entries.iter().map(|e| {
            let key = update_key(report.scope, &e.name);
            let pending = e.outcome == SkillRestoreOutcome::NeedsApproval
                && e.preview.is_some()
                && !restore.approved.contains(&key);
            match (&e.preview, pending) {
                (Some(preview), true) => {
                    let (library, preview, scope) =
                        (library.downgrade(), preview.clone(), report.scope);
                    div()
                        .h(zpx(36.0))
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .px(zpx(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .typed(Type::Body)
                                .text_color(t.ink)
                                .child(e.name.clone()),
                        )
                        .child(
                            Btn::new(format!("restore-review:{key}"), "Review")
                                .small()
                                .disabled(l.reviewing())
                                .render(
                                    move |_, window, cx| {
                                        let _ = library.update(cx, |l, cx| {
                                            if l.reviewing() {
                                                return;
                                            }
                                            l.open_review(
                                                preview.clone(),
                                                scope,
                                                Vec::new(),
                                                Some(key.clone()),
                                                window,
                                                cx,
                                            )
                                        });
                                    },
                                    cx,
                                ),
                        )
                        .into_any_element()
                }
                _ => restore_step(report.scope, e, cx),
            }
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(widgets::dim_label(
                if report.scope == SkillScope::Project {
                    "This project"
                } else {
                    "Global"
                },
                cx,
            ))
            .child(step_list(rows, cx))
    });
    div()
        .flex()
        .flex_col()
        .gap(zpx(12.0))
        .children(sections)
        .into_any_element()
}

fn restore_step(_scope: SkillScope, e: &SkillRestoreEntry, cx: &App) -> AnyElement {
    let status = match e.outcome {
        SkillRestoreOutcome::Failed => StepStatus::Failed,
        SkillRestoreOutcome::Skipped => StepStatus::Skipped,
        _ => StepStatus::Done,
    };
    let label = match &e.detail {
        Some(detail) => format!("{}: {detail}", e.name),
        None => e.name.clone(),
    };
    let detail = if e.outcome == SkillRestoreOutcome::NeedsApproval {
        "approved"
    } else {
        restore_label(e.outcome)
    };
    step_row(label, Some(status), Some(detail.to_string()), cx)
}

fn open_restore_dialog(library: Entity<SkillLibrary>, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, window, cx| {
        let done = {
            let library = library.downgrade();
            move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                let _ = library.update(cx, |l, cx| {
                    l.restore = None;
                    cx.notify();
                });
            }
        };
        let closed = {
            let library = library.downgrade();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = library.update(cx, |l, cx| {
                    l.restore = None;
                    cx.notify();
                });
            }
        };
        sized(dialog, Size::Lg, window)
            .close_button(false)
            .title(hyprlayer_ui::dialog::title("Restore skills"))
            .on_close(closed)
            .child(tracked(
                "skills-restore-dialog",
                div().relative().child(restore_body(&library, cx)),
            ))
            .footer(
                div().w_full().flex().justify_end().child(
                    Btn::new("skills-restore-done", "Done")
                        .primary()
                        .render(done, cx),
                ),
            )
    });
}

impl Render for SkillLibrary {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(browse) = &self.browse {
            return tracked(
                "skill-library",
                div().relative().size_full().child(browse.clone()),
            );
        }
        let all = self.skills(cx).cloned();
        let Some(all) = all else {
            let body = match self.scope.skills.read(cx).error() {
                Some(e) => error_note("skills-list-error", e, None, cx),
                None => spinner(cx).into_any_element(),
            };
            return tracked(
                "skill-library",
                div().relative().size_full().p(zpx(16.0)).child(body),
            );
        };
        let list = self.render_list(&all, window, cx);
        let selected = self
            .selected
            .as_ref()
            .and_then(|p| all.iter().find(|s| &s.path == p))
            .cloned();
        let detail = match selected {
            Some(skill) => {
                let update = self.has_update(&skill);
                let attached: Vec<(String, String, AgentTab)> =
                    attached_agents(&skill, self.agents(cx))
                        .into_iter()
                        .map(|a| {
                            let tab = if is_system(a) {
                                AgentTab::System
                            } else {
                                AgentTab::Yours
                            };
                            (a.path.clone(), a.name.clone(), tab)
                        })
                        .collect();
                let reviewing = self.reviewing();
                let view = self.detail(&skill, window, cx);
                view.update(cx, |d, cx| d.sync(skill, update, attached, reviewing, cx));
                view.into_any_element()
            }
            None => empty_state("Select a skill", cx).into_any_element(),
        };
        tracked(
            "skill-library",
            div().relative().size_full().child(frame(list, detail, cx)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size, TestAppContext};
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_ui::theme;
    use hyprlayer_ui::track::Tracker;

    use crate::connection::Connection;
    use crate::io::Io;

    struct EmptyRoot;
    impl Render for EmptyRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    struct SkillsHost {
        lib: Entity<SkillLibrary>,
        skills: Vec<SkillFile>,
    }

    impl Render for SkillsHost {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let body = self
                .lib
                .update(cx, |lib, cx| lib.render_list(&self.skills, window, cx));
            div().size_full().flex().child(body)
        }
    }

    fn sample_skills(n: usize) -> Vec<SkillFile> {
        (0..n)
            .map(|i| SkillFile {
                path: format!("/skills/skill-{i:03}/SKILL.md"),
                dir: format!("/skills/skill-{i:03}"),
                source: "user".into(),
                plugin: None,
                rank: 0,
                managed: false,
                name: format!("skill-{i:03}"),
                slash_name: format!("skill-{i:03}"),
                agent_ref: format!("skill-{i:03}"),
                description: if i % 2 == 0 {
                    format!("Skill description number {i}")
                } else {
                    String::new()
                },
                user_only: false,
                chars: 120,
                bytes: 120.0,
                frontmatter: Vec::new(),
                assets: Vec::new(),
                targets: Vec::new(),
                installed: false,
                origin: None,
            })
            .collect()
    }

    #[gpui::test]
    fn skills_list_virtualizes_500_skills(cx: &mut TestAppContext) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hl-skills-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let (_, cx) = cx.add_window_view(|_, _| EmptyRoot);
        let (lib, host) = cx.update(|window, cx| {
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let bootstrap = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let workstreams = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move {
                        c.list_workstreams(String::new(), false).await
                    }),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let sessions = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_active_sessions().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let ptys = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_pty_agents(None).await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let settings = cx.new(|cx| {
                crate::features::settings::store::Settings::new(
                    bootstrap.clone(),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            let services = Services::new(
                connection.clone(),
                io.clone(),
                bootstrap,
                workstreams,
                sessions,
                ptys,
                settings,
            );
            let toast = cx.new(|_| Toast::default());
            let scope = Scope {
                project: None,
                agents: cx.new(|cx| {
                    Query::new(
                        None,
                        &[],
                        fetch(|c: Arc<RpcClient>, p: Option<String>| async move {
                            c.list_agent_files(p).await
                        }),
                        connection.clone(),
                        io.clone(),
                        cx,
                    )
                }),
                skills: cx.new(|cx| {
                    Query::new(
                        None,
                        &[],
                        fetch(|c: Arc<RpcClient>, p: Option<String>| async move {
                            c.list_skill_files(p).await
                        }),
                        connection.clone(),
                        io.clone(),
                        cx,
                    )
                }),
                agent_skills: cx.new(|cx| {
                    Query::new(
                        None,
                        &[],
                        fetch(|c: Arc<RpcClient>, p: Option<String>| async move {
                            c.agent_skills(p).await
                        }),
                        connection,
                        io,
                        cx,
                    )
                }),
                toast,
            };
            let lib = cx.new(|cx| SkillLibrary::new(services, scope, window, cx));
            let host = cx.new(|_| SkillsHost {
                lib: lib.clone(),
                skills: sample_skills(500),
            });
            (lib, host)
        });

        cx.update(|_, cx| Tracker::clear(cx));
        lib.update(cx, |l, _| l.built_rows.set(0));
        cx.draw(point(px(0.), px(0.)), size(px(360.), px(600.)), |_, _| {
            div().size_full().flex().child(host.clone())
        });

        let built = lib.read_with(cx, |l, _| l.built_rows.get());
        assert!(
            built > 0 && built < 40,
            "expected only visible + overdraw rows for 500 skills, got {built}"
        );
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "skill-row:/skills/skill-000/SKILL.md").is_some());
            assert!(Tracker::find(cx, "skill-row:/skills/skill-499/SKILL.md").is_none());
        });
    }
}
