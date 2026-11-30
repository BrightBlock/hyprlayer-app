//! The skill library (`SkillLibrary.tsx`, `skills.ts`): the list with its filters, updates and
//! restore, beside the detail, the add dialog and the skills.sh browser. Every write goes through
//! the server's skill RPCs (ADR-0010).

mod browse;
mod detail;
mod install;
mod widgets;

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, AppContext as _, Context, Entity, EventEmitter,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::input::{Input, InputEvent, InputState};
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
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use self::browse::SkillSourceBrowse;
use self::detail::{DetailEvent, SkillDetail};
use self::install::{AddEvent, AddSkill, FlowEvent, InstallFlow, Mode};
use self::widgets::{
    badge, empty_note, empty_state, error_note, spinner, step_list, step_row, Btn, Tone,
};
use super::chrome::{frame, list_card_row, list_header, nav_filter_row, nav_group_label, Card};
use super::{Scope, SkillFiles, WorkshopRequest};
use crate::error::UiError;
use crate::features::agents::{is_system, AgentTab};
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
    if s.managed {
        return "Hyprlayer".into();
    }
    match s.source.as_str() {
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
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return text;
    };
    let mut from = 0;
    while let Some(at) = rest[from..].find("\n---") {
        let tail = rest[from + at + 4..].trim_start_matches([' ', '\t']);
        if tail.is_empty() {
            return tail;
        }
        if let Some(body) = tail
            .strip_prefix("\r\n")
            .or_else(|| tail.strip_prefix('\n'))
        {
            return body;
        }
        from += at + 1;
    }
    text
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
    if raw.starts_with('[') {
        if let Ok(serde_json::Value::Array(list)) = serde_json::from_str::<Value>(raw) {
            return list
                .iter()
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
    raw.split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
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
    let mut rows = vec![FileRow {
        path: "SKILL.md".into(),
        name: "SKILL.md".into(),
        depth: 0,
        dir: false,
        bytes: Some(s.bytes),
    }];
    let mut seen = BTreeSet::new();
    for asset in &s.assets {
        let parts: Vec<&str> = asset.rel_path.split('/').collect();
        for i in 0..parts.len().saturating_sub(1) {
            let dir = parts[..=i].join("/");
            if !seen.insert(dir.clone()) {
                continue;
            }
            rows.push(FileRow {
                path: dir,
                name: parts[i].to_string(),
                depth: i,
                dir: true,
                bytes: None,
            });
        }
        rows.push(FileRow {
            path: asset.rel_path.clone(),
            name: parts.last().copied().unwrap_or_default().to_string(),
            depth: parts.len().saturating_sub(1),
            dir: false,
            bytes: Some(asset.bytes),
        });
    }
    rows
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

/// `formatCompactCount`: floors at every step, so a count never reads larger than it is.
pub fn compact_count(n: f64) -> String {
    if !n.is_finite() || n < 0.0 {
        return "0".into();
    }
    let whole = n.floor() as u64;
    let unit = [(1_000_000u64, "M"), (1_000, "k")]
        .into_iter()
        .find(|(size, _)| whole >= *size);
    let Some((size, suffix)) = unit else {
        return whole.to_string();
    };
    let tenths = whole / (size / 10);
    let (units, tenth) = (tenths / 10, tenths % 10);
    if units >= 10 || tenth == 0 {
        format!("{units}{suffix}")
    } else {
        format!("{units}.{tenth}{suffix}")
    }
}

/// `n.toLocaleString()` in en-US.
pub fn grouped(n: f64) -> String {
    let digits = (n.max(0.0).round() as u64).to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `formatElapsed`.
pub fn format_elapsed(ms: f64) -> String {
    let total = ms.max(0.0) / 1000.0;
    if total < 60.0 {
        return format!("{total:.1}s");
    }
    let minutes = (total / 60.0).floor() as u64;
    if minutes < 60 {
        return format!("{minutes}m {:02}s", (total % 60.0).floor() as u64);
    }
    format!("{}h {:02}m", minutes / 60, minutes % 60)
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

/// `useToast`'s title and detail, shown at the section's bottom right as the webview's toast is,
/// clear of the header actions a top-right notification would cover.
#[derive(Default)]
pub struct Toast {
    shown: Option<(String, String)>,
    generation: u64,
}

const TOAST_FOR: std::time::Duration = std::time::Duration::from_secs(5);

/// `invalidateSkills`: no runtime event names a skill write, so the writer re-reads these.
#[derive(Clone)]
pub struct Refresh {
    pub skills: SkillFiles,
    pub locks: Locks,
    pub written: Entity<Written>,
    pub toast: Entity<Toast>,
}

impl Refresh {
    pub fn after_write(&self, cx: &mut App) {
        self.skills.update(cx, |q, cx| q.invalidate(cx));
        self.locks.update(cx, |q, cx| q.invalidate(cx));
        self.written.update(cx, |_, cx| cx.notify());
    }

    pub fn toast(&self, title: &str, detail: &str, cx: &mut App) {
        let shown = Some((title.to_string(), detail.to_string()));
        self.toast.update(cx, |t, cx| {
            t.shown = shown;
            t.generation += 1;
            cx.notify();
        });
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
    error: Option<UiError>,
    /// A just-added skill, selected once the re-read list has its row.
    added: Option<(String, SkillScope)>,
    add: Option<WeakEntity<AddSkill>>,
    review: Option<Review>,
    restore: Option<Restore>,
    /// `skillDetailWide`, shared by every detail; not persisted.
    wide: Entity<bool>,
    _toast_timer: Option<gpui::Task<()>>,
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
        let toast = cx.new(|_| Toast::default());
        let refresh = Refresh {
            skills: scope.skills.clone(),
            locks: locks.clone(),
            written: written.clone(),
            toast: toast.clone(),
        };
        let wide = cx.new(|_| false);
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
            cx.observe(&toast, |this, toast, cx| this.time_toast(toast, cx)),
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
            error: None,
            added: None,
            add: None,
            review: None,
            restore: None,
            wide,
            _toast_timer: None,
            _subscriptions: subscriptions,
        }
    }

    /// Hides the shown toast after `TOAST_FOR`, unless a newer one replaced it.
    fn time_toast(&mut self, toast: Entity<Toast>, cx: &mut Context<Self>) {
        let generation = toast.read(cx).generation;
        if toast.read(cx).shown.is_some() {
            self._toast_timer = Some(cx.spawn(async move |_, cx| {
                cx.background_executor().timer(TOAST_FOR).await;
                toast.update(cx, |t, cx| {
                    if t.generation == generation {
                        t.shown = None;
                        cx.notify();
                    }
                });
            }));
        }
        cx.notify();
    }

    fn render_toast(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let (title, detail) = self.refresh.toast.read(cx).shown.clone()?;
        let toast = self.refresh.toast.clone();
        Some(
            div()
                .absolute()
                .right(px(24.0))
                .bottom(px(24.0))
                .flex()
                .items_start()
                .child(tracked(
                    "skills-toast-dismiss",
                    div()
                        .id("skills-toast-dismiss")
                        .relative()
                        .mr(px(-16.0))
                        .mt(px(8.0))
                        .h(px(24.0))
                        .px(px(8.0))
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .text_color(t.ink_dim)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(move |_, _, cx| {
                            toast.update(cx, |t, cx| {
                                t.shown = None;
                                cx.notify();
                            })
                        })
                        .child(hyprlayer_ui::icon::icon(
                            hyprlayer_ui::icon::Key::Close,
                            hyprlayer_ui::icon::Size::Xs,
                        )),
                ))
                .child(tracked(
                    "skills-toast",
                    div()
                        .relative()
                        .min_w(px(288.0))
                        .max_w(px(384.0))
                        .flex()
                        .items_start()
                        .gap(px(12.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .px(px(16.0))
                        .py(px(14.0))
                        .shadow_lg()
                        .child(
                            div()
                                .size(px(24.0))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(t.ok)
                                .text_color(t.surface)
                                .child(hyprlayer_ui::icon::icon(
                                    hyprlayer_ui::icon::Key::Check,
                                    hyprlayer_ui::icon::Size::Xs,
                                )),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .child(
                                    div()
                                        .typed(Type::Body)
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(t.ink)
                                        .child(title),
                                )
                                .when(!detail.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .mt(px(2.0))
                                            .typed(Type::Ui)
                                            .text_color(t.ink_dim)
                                            .child(detail),
                                    )
                                }),
                        ),
                ))
                .into_any_element(),
        )
    }

    /// The scope changed: `onProject` clears the selected skill and its tab.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.locks = read_locks(&self.services, scope.project.clone(), cx);
        self.refresh.skills = scope.skills.clone();
        self.refresh.locks = self.locks.clone();
        self.place = place(&self.services, scope.project.clone(), cx);
        self._subscriptions.truncate(3);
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

    fn needs_restore(&self, cx: &App) -> bool {
        self.locks
            .read(cx)
            .last()
            .is_some_and(|l| l.iter().any(|l| l.state != SkillLockState::Ok))
    }

    /// `onSelect`: a new skill opens on its last tab, none clears it.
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
                    this.open_review((**preview).clone(), *scope, Vec::new(), None, window, cx)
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
        let mut scopes: Vec<SkillScope> = Vec::new();
        for l in self.locks.read(cx).last().into_iter().flatten() {
            if l.state != SkillLockState::Ok && !scopes.contains(&l.scope) {
                scopes.push(l.scope);
            }
        }
        self.restoring = true;
        self.error = None;
        cx.notify();
        let project = self.scope.project.clone();
        let asked = project.clone();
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
                this.restoring = false;
                this.refresh.after_write(cx);
                if this.scope.project != asked {
                    return;
                }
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
                .gap(px(16.0))
                .child(
                    div()
                        .child(nav_group_label("Source", None, cx))
                        .child(div().flex().flex_col().gap(px(2.0)).children(sources)),
                )
                .child(
                    div()
                        .child(nav_group_label("Browse", None, cx))
                        .child(div().flex().flex_col().gap(px(2.0)).child(browse)),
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
        let mut actions: Vec<AnyElement> = Vec::new();
        if has_installed {
            actions.push(
                Btn::new("skills-check-updates", "Check for updates")
                    .small()
                    .busy(checking)
                    .render(cx.listener(|this, _, _, cx| this.check_updates(cx)), cx)
                    .into_any_element(),
            );
        }
        if has_installed && !outdated.is_empty() {
            actions.push(
                Btn::new("skills-update-all", "Update all")
                    .small()
                    .busy(self.updating)
                    .render(
                        cx.listener(|this, _, window, cx| {
                            if this.updating {
                                return;
                            }
                            let queue = this.outdated();
                            this.run_updates(queue, window, cx)
                        }),
                        cx,
                    )
                    .into_any_element(),
            );
        }
        if self.needs_restore(cx) {
            actions.push(
                Btn::new("skills-restore", "Restore")
                    .small()
                    .busy(self.restoring)
                    .render(
                        cx.listener(|this, _, window, cx| this.run_restore(window, cx)),
                        cx,
                    )
                    .into_any_element(),
            );
        }
        let header = list_header(
            format!(
                "{} · {}",
                self.filter.label(),
                plural(visible.len(), "skill")
            ),
            (!actions.is_empty()).then(|| {
                div()
                    .flex()
                    .gap(px(2.0))
                    .children(actions)
                    .into_any_element()
            }),
            cx,
        );
        let mut notes: Vec<AnyElement> = Vec::new();
        if let Some(e) = self.scope.skills.read(cx).error() {
            notes.push(error_note("skills-list-error", e, None, cx));
        }
        if let Updates::Failed(e) = &self.updates {
            notes.push(error_note("skills-updates-error", e, None, cx));
        }
        if let Some(e) = &self.error {
            let dismiss = cx.listener(|this, _, _, cx| {
                this.error = None;
                cx.notify();
            });
            notes.push(error_note("skills-error", e, Some(Box::new(dismiss)), cx));
        }
        let rows: Vec<AnyElement> = visible.iter().map(|s| self.render_row(s, cx)).collect();
        let empty = visible.is_empty()
            && self.scope.skills.read(cx).error().is_none()
            && self.scope.skills.read(cx).settled();
        let query = self.search.read(cx).value().trim().to_string();
        let _ = window;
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
                    .p(px(12.0))
                    .child(tracked(
                        "skills-search",
                        div().relative().child(Input::new(&self.search)),
                    )),
            )
            .child(
                div()
                    .id("skills-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(8.0))
                    .pt(px(8.0))
                    .pb(px(12.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(notes)
                    .children(rows)
                    .when(empty, |el| {
                        el.child(empty_note(
                            if query.is_empty() {
                                "No skills".to_string()
                            } else {
                                format!("No skills match “{query}”")
                            },
                            cx,
                        ))
                    }),
            )
            .into_any_element()
    }

    fn render_row(&self, s: &SkillFile, cx: &mut Context<Self>) -> AnyElement {
        let id = format!("skill-row:{}", s.path);
        let mut badges = vec![badge(source_label(s), Tone::Dim, cx)];
        if s.user_only {
            badges.push(badge("User-only", Tone::Dim, cx));
        }
        if s.installed {
            badges.extend(
                s.targets
                    .iter()
                    .map(|t| badge(target_badge(*t), Tone::Dim, cx)),
            );
        }
        if self.has_update(s) {
            badges.push(badge("Update", Tone::Accent, cx));
        }
        let card = Card {
            title: s.name.clone().into(),
            badges: Some(
                div()
                    .flex()
                    .gap(px(4.0))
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
        tracked(
            id.clone(),
            list_card_row(
                SharedString::from(id),
                card,
                self.selected.as_deref() == Some(&s.path),
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.select(Some(path.clone()), cx))),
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
            "toast": self.refresh.toast.read(cx).shown.as_ref().map(|(title, detail)| json!({ "title": title, "detail": detail })),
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
    let mut sections: Vec<AnyElement> = Vec::new();
    for report in &restore.reports {
        let mut rows: Vec<AnyElement> = Vec::new();
        for e in &report.entries {
            let key = update_key(report.scope, &e.name);
            let pending = e.outcome == SkillRestoreOutcome::NeedsApproval
                && e.preview.is_some()
                && !restore.approved.contains(&key);
            rows.push(match (&e.preview, pending) {
                (Some(preview), true) => {
                    let (library, preview, scope) =
                        (library.downgrade(), preview.clone(), report.scope);
                    div()
                        .h(px(36.0))
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(12.0))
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
                                .render(
                                    move |_, window, cx| {
                                        let _ = library.update(cx, |l, cx| {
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
            });
        }
        sections.push(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(widgets::dim_label(
                    if report.scope == SkillScope::Project {
                        "This project"
                    } else {
                        "Global"
                    },
                    cx,
                ))
                .child(step_list(rows, cx))
                .into_any_element(),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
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
    window.open_dialog(cx, move |dialog, _, cx| {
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
        sized(dialog, Size::Lg)
            .title("Restore skills")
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
        let toast = self.render_toast(cx);
        if let Some(browse) = &self.browse {
            return tracked(
                "skill-library",
                div()
                    .relative()
                    .size_full()
                    .child(browse.clone())
                    .children(toast),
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
                div().relative().size_full().p(px(16.0)).child(body),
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
                let view = self.detail(&skill, window, cx);
                view.update(cx, |d, cx| d.sync(skill, update, attached, cx));
                view.into_any_element()
            }
            None => empty_state("Select a skill", cx).into_any_element(),
        };
        tracked(
            "skill-library",
            div()
                .relative()
                .size_full()
                .child(frame(list, detail, cx))
                .children(toast),
        )
    }
}
