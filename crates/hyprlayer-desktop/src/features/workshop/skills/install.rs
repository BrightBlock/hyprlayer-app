//! Installing from a preview (`SkillInstallFlow.tsx`), the add dialog around it
//! (`AddSkillDialog.tsx`) and the update or restore approval (`SkillReviewDialog.tsx`).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::Focusable as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::skill_sources::{
    SkillChanges, SkillConflict, SkillConflictReason, SkillInstallPreview, SkillInstallReport,
    SkillInstallStepKind, SkillSourceInput, SkillfishCandidate,
};
use hyprlayer_models::{SkillScope, SkillTarget, StepStatus};
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::widgets::{dim_label, preview_file_row, step_list, step_row};
use super::{
    Place, Refresh, SkillLibrary, TARGETS, call_in, format_elapsed, scope_key, source_line,
    target_label,
};
use crate::error::UiError;
use crate::features::workshop::chrome::{
    Btn, Segment, callout, card, error_note, segmented, text_input, toggle_row,
};
use crate::format::plural;
use crate::query::{Query, fetch};
use crate::services::Services;

/// What installing a token does: add a new skill, or replace the locked one an update or a
/// restore approves, whose scope and links come from the lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Add,
    Replace { scope: SkillScope, restoring: bool },
}

/// One preview's install. Its token is single-use, so `Failed` offers only a fresh preview.
pub enum Run {
    Ready,
    Installing,
    Done(SkillInstallReport),
    Failed(UiError),
}

pub enum FlowEvent {
    Installed,
    PreviewAgain,
}

const SCOPES: [SkillScope; 2] = [SkillScope::Project, SkillScope::Global];

fn step_label(kind: SkillInstallStepKind, target: Option<SkillTarget>) -> String {
    match (kind, target) {
        (SkillInstallStepKind::Link, Some(t)) => format!("Linked for {}", target_label(t)),
        (SkillInstallStepKind::Link, None) => "Linked".into(),
        (SkillInstallStepKind::Verify, _) => "Verified the files".into(),
        (SkillInstallStepKind::Store, _) => "Copied into the store".into(),
        (SkillInstallStepKind::Lock, _) => "Recorded in skills.lock".into(),
    }
}

fn step_key(kind: SkillInstallStepKind) -> &'static str {
    match kind {
        SkillInstallStepKind::Verify => "verify",
        SkillInstallStepKind::Store => "store",
        SkillInstallStepKind::Link => "link",
        SkillInstallStepKind::Lock => "lock",
    }
}

fn step_time(ms: f64) -> String {
    if ms < 1000.0 {
        format!("{} ms", ms.round() as u64)
    } else {
        format_elapsed(ms)
    }
}

fn conflict_line(name: &str, c: &SkillConflict) -> String {
    match c.reason {
        SkillConflictReason::Reserved => format!("/{name} is a stage command."),
        SkillConflictReason::Installed => format!(
            "A skill named {name} is already installed {}.",
            if c.scope == SkillScope::Global {
                "globally"
            } else {
                "in this project"
            }
        ),
        SkillConflictReason::Taken => format!("A skill named {name} already exists there."),
    }
}

/// `trustLine`.
fn trust_line(preview: &SkillInstallPreview) -> Option<String> {
    let scripts = preview.files.iter().filter(|f| f.script).count();
    let executables = preview.files.iter().filter(|f| f.executable).count();
    let has: Vec<String> = [
        preview.flags.scripts.then(|| plural(scripts, "script")),
        preview.flags.executables.then(|| {
            if executables == 1 {
                "an executable".to_string()
            } else {
                plural(executables, "executable")
            }
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    let risky = !has.is_empty();
    let parts: Vec<String> = [
        risky.then(|| format!("Includes {}.", has.join(" and "))),
        preview.flags.bash_allowed.then(|| {
            if risky {
                "Agents can run them with Bash.".to_string()
            } else {
                "Pre-approves Bash.".to_string()
            }
        }),
        risky.then(|| "Install at your own risk: Hyprlayer doesn't vet skill code.".to_string()),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn change_summary(changes: &SkillChanges, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let groups = [
        ("changed", &changes.changed),
        ("added", &changes.added),
        ("removed", &changes.removed),
    ];
    let line = groups
        .iter()
        .map(|(label, files)| format!("{} {label}", files.len()))
        .collect::<Vec<_>>()
        .join(" · ");
    tracked(
        "skill-install-changes",
        div()
            .relative()
            .flex()
            .flex_col()
            .gap(zpx(4.0))
            .child(dim_label(line, cx))
            .children(groups.iter().flat_map(|(_, files)| {
                files.iter().map(move |f| {
                    div()
                        .truncate()
                        .typed(Type::Meta)
                        .text_color(t.ink)
                        .child(f.clone())
                })
            })),
    )
    .into_any_element()
}

/// `SkillInstallFlow`.
pub struct InstallFlow {
    services: Services,
    place: Place,
    refresh: Refresh,
    preview: SkillInstallPreview,
    mode: Mode,
    picked: Option<SkillScope>,
    targets: Vec<SkillTarget>,
    run: Run,
}

impl EventEmitter<FlowEvent> for InstallFlow {}

impl InstallFlow {
    pub fn new(
        services: Services,
        place: Place,
        refresh: Refresh,
        preview: SkillInstallPreview,
        mode: Mode,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            services,
            place,
            refresh,
            preview,
            mode,
            picked: None,
            targets: TARGETS.to_vec(),
            run: Run::Ready,
        }
    }

    pub fn busy(&self) -> bool {
        matches!(self.run, Run::Installing)
    }

    pub fn report(&self) -> Option<&SkillInstallReport> {
        match &self.run {
            Run::Done(report) => Some(report),
            _ => None,
        }
    }

    fn conflict(&self, scope: SkillScope) -> Option<&SkillConflict> {
        self.preview.conflicts.iter().find(|c| c.scope == scope)
    }

    fn enabled(&self, scope: SkillScope) -> bool {
        !(scope == SkillScope::Project && self.place.project.is_none())
            && self.conflict(scope).is_none()
    }

    /// The pick if it's still enabled, else the first enabled scope; a replace keeps the lock's.
    fn scope(&self) -> Option<SkillScope> {
        match self.mode {
            Mode::Replace { scope, .. } => Some(scope),
            Mode::Add => self
                .picked
                .filter(|s| self.enabled(*s))
                .or_else(|| SCOPES.into_iter().find(|s| self.enabled(*s))),
        }
    }

    fn verb(&self) -> &'static str {
        match self.mode {
            Mode::Replace {
                restoring: true, ..
            } => "Restore",
            _ => "Update",
        }
    }

    fn pick(&mut self, scope: SkillScope, cx: &mut Context<Self>) {
        self.picked = Some(scope);
        cx.notify();
    }

    fn toggle_target(&mut self, target: SkillTarget, cx: &mut Context<Self>) {
        if let Some(at) = self.targets.iter().position(|t| *t == target) {
            self.targets.remove(at);
        } else {
            self.targets.push(target);
        }
        cx.notify();
    }

    /// Only `Ready` installs: `Installing` is the latch, and a spent or failed token needs a new preview.
    pub fn install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.run, Run::Ready) {
            return;
        }
        let Some(scope) = self.scope() else {
            return;
        };
        let targets: Vec<SkillTarget> = match self.mode {
            Mode::Replace { .. } => Vec::new(),
            Mode::Add => TARGETS
                .into_iter()
                .filter(|t| self.targets.contains(t))
                .collect(),
        };
        if self.mode == Mode::Add && targets.is_empty() {
            return;
        }
        self.run = Run::Installing;
        cx.notify();
        let (project, token) = (self.place.project.clone(), self.preview.token.clone());
        call_in(
            &self.services,
            move |c: Arc<RpcClient>| async move {
                c.install_skill(project, token, scope, targets).await
            },
            |this: &mut Self, result, _, cx| {
                match result {
                    Ok(report) => {
                        this.refresh.after_write(cx);
                        let title = match this.mode {
                            Mode::Add => "Skill added",
                            Mode::Replace {
                                restoring: true, ..
                            } => "Skill restored",
                            Mode::Replace { .. } => "Skill updated",
                        };
                        this.refresh.toast(title, &this.preview.name, cx);
                        this.run = Run::Done(report);
                        cx.emit(FlowEvent::Installed);
                    }
                    Err(e) => this.run = Run::Failed(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn render_header(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        div()
            .min_w_0()
            .child(
                div()
                    .truncate()
                    .typed(Type::H3)
                    .text_color(t.ink)
                    .child(self.preview.name.clone()),
            )
            .child(
                div()
                    .truncate()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(source_line(&self.preview)),
            )
            .into_any_element()
    }

    fn render_form(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let scope = self.scope();
        let title = match self.mode {
            Mode::Add => "Add to your skills".to_string(),
            Mode::Replace { .. } => format!("{} skill", self.verb()),
        };
        let add_fields = (self.mode == Mode::Add).then(|| {
            let segments = SCOPES
                .into_iter()
                .map(|s| {
                    let enabled = self.enabled(s);
                    Segment {
                        id: format!("skill-install-scope:{}", scope_key(s)).into(),
                        label: if s == SkillScope::Project {
                            "This project".into()
                        } else {
                            "Global".into()
                        },
                        on: scope == Some(s),
                        disabled: !enabled,
                        on_click: Some(Box::new(
                            cx.listener(move |this, _, _, cx| this.pick(s, cx)),
                        )),
                    }
                })
                .collect();
            let note = scope
                .and_then(|s| self.conflict(s))
                .or_else(|| self.preview.conflicts.first());
            let hint = match note {
                Some(c) => Some(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.warn_ink)
                        .child(conflict_line(&self.preview.name, c)),
                ),
                None => (scope == Some(SkillScope::Project)).then(|| {
                    div().typed(Type::Meta).text_color(t.ink_dim).child(format!(
                        "Lands in {} · commit it to share",
                        self.place.name.as_deref().unwrap_or("the project")
                    ))
                }),
            };
            [
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(dim_label("Install to", cx))
                    .child(
                        div()
                            .flex()
                            .child(segmented(segments, false, Ground::Panel, cx)),
                    )
                    .children(hint),
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(4.0))
                    .child(dim_label("For these agents", cx))
                    .children(TARGETS.into_iter().map(|target| {
                        let on = self.targets.contains(&target);
                        toggle_row(
                            format!("skill-install-target:{}", target.as_str()),
                            target_label(target),
                            on,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_target(target, cx)))
                    })),
            ]
        });
        let trust =
            trust_line(&self.preview).map(|trust| callout(Tone::Warn, Key::Warning, trust, cx));
        let failed = match &self.run {
            Run::Failed(e) => Some(e.clone()),
            _ => None,
        };
        let action = if failed.is_some() {
            Btn::new("skill-install-again", "Preview again").render(
                cx.listener(|_, _, _, cx| cx.emit(FlowEvent::PreviewAgain)),
                cx,
            )
        } else {
            let label = match self.mode {
                Mode::Add => "Add to skills",
                Mode::Replace { .. } => self.verb(),
            };
            let blocked = scope.is_none() || (self.mode == Mode::Add && self.targets.is_empty());
            Btn::new("skill-install-submit", label)
                .primary()
                .busy(self.busy())
                .disabled(blocked)
                .render(
                    cx.listener(|this, _, window, cx| this.install(window, cx)),
                    cx,
                )
        };
        // `space-y-3` is each child's bottom margin, and `CardTitle`'s `mb-0` drops the title's.
        card(cx)
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(
                div()
                    .mb(zpx(-12.0))
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(title),
            )
            .children(add_fields.into_iter().flatten())
            .children(trust)
            .children(
                failed
                    .as_ref()
                    .map(|e| error_note("skill-install-error", e, None, cx)),
            )
            .child(div().flex().justify_end().child(action))
            .into_any_element()
    }

    fn render_files(&self, cx: &App) -> AnyElement {
        let rows: Vec<AnyElement> = self
            .preview
            .files
            .iter()
            .map(|f| {
                preview_file_row(&f.rel_path, f.bytes, f.script || f.executable, false, cx)
                    .px(zpx(12.0))
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(dim_label(
                format!("Files · {}", self.preview.files.len()),
                cx,
            ))
            .child(
                div()
                    .id("skill-install-files")
                    .max_h(zpx(224.0))
                    .overflow_y_scroll()
                    .rounded(zpx(6.0))
                    .child(step_list(rows, cx)),
            )
            .into_any_element()
    }

    pub fn dump(&self, _cx: &App) -> Value {
        let (state, error, steps) = match &self.run {
            Run::Ready => ("ready", None, Value::Null),
            Run::Installing => ("installing", None, Value::Null),
            Run::Done(report) => (
                "done",
                None,
                json!(
                    report
                        .steps
                        .iter()
                        .map(|s| json!({
                            "kind": step_key(s.kind),
                            "target": s.target.map(SkillTarget::as_str),
                            "status": s.status,
                        }))
                        .collect::<Vec<_>>()
                ),
            ),
            Run::Failed(e) => ("failed", Some(e.message.clone()), Value::Null),
        };
        let mode = match self.mode {
            Mode::Add => "add",
            Mode::Replace {
                restoring: true, ..
            } => "restore",
            Mode::Replace { .. } => "update",
        };
        json!({
            "name": self.preview.name,
            "mode": mode,
            "scope": self.scope().map(scope_key),
            "targets": TARGETS.into_iter().filter(|t| self.targets.contains(t)).map(SkillTarget::as_str).collect::<Vec<_>>(),
            "conflicts": self.preview.conflicts.iter().map(|c| scope_key(c.scope)).collect::<Vec<_>>(),
            "files": self.preview.files.len(),
            "changes": self.preview.changes.as_ref().map(|c| json!({ "added": c.added, "removed": c.removed, "changed": c.changed })),
            "state": state,
            "error": error,
            "steps": steps,
        })
    }
}

impl Render for InstallFlow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(cx);
        if let Run::Done(report) = &self.run {
            let rows: Vec<AnyElement> = report
                .steps
                .iter()
                .map(|s| {
                    let label = step_label(s.kind, s.target);
                    let label = match (s.status, &s.detail) {
                        (StepStatus::Skipped | StepStatus::Failed, Some(why)) => {
                            format!("{label}: {why}")
                        }
                        _ => label,
                    };
                    let detail = [s.detail.clone(), Some(step_time(s.elapsed_ms))]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" · ");
                    step_row(label, Some(s.status), Some(detail), cx)
                })
                .collect();
            return tracked(
                "skill-install",
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(zpx(12.0))
                    .child(header)
                    .child(tracked(
                        "skill-install-steps",
                        div().relative().child(step_list(rows, cx)),
                    )),
            );
        }
        let form = self.render_form(cx);
        let changes = self.preview.changes.as_ref().map(|c| change_summary(c, cx));
        let files = self.render_files(cx);
        tracked(
            "skill-install",
            div()
                .relative()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(header)
                .child(form)
                .children(changes)
                .child(files),
        )
    }
}

/// `AddSkillDialog`'s steps: the link form, its preview in flight, then the flow on that preview.
enum Step {
    Idle(Option<UiError>),
    Previewing,
    Reviewing {
        flow: Entity<InstallFlow>,
        _events: Subscription,
    },
}

pub enum AddEvent {
    Done { folder: String, scope: SkillScope },
}

type Candidates = Entity<Query<Option<String>, Vec<SkillfishCandidate>>>;

pub struct AddSkill {
    services: Services,
    place: Place,
    refresh: Refresh,
    link: Entity<InputState>,
    candidates: Candidates,
    importing: bool,
    step: Step,
    /// Bumps per preview, so one for a link since abandoned is dropped.
    asked: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AddEvent> for AddSkill {}

impl AddSkill {
    pub fn new(
        services: Services,
        place: Place,
        refresh: Refresh,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let link = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Paste a GitHub link to a skill folder")
        });
        let candidates = services.query(
            place.project.clone(),
            &[],
            fetch(|c: Arc<RpcClient>, p: Option<String>| async move {
                c.list_skillfish_candidates(p).await
            }),
            cx,
        );
        let subscriptions = vec![
            cx.subscribe_in(
                &link,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        let spec = this.link.read(cx).value().trim().to_string();
                        this.preview(spec, window, cx);
                    }
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
            cx.observe(&candidates, |_, _, cx| cx.notify()),
        ];
        Self {
            services,
            place,
            refresh,
            link,
            candidates,
            importing: false,
            step: Step::Idle(None),
            asked: 0,
            _subscriptions: subscriptions,
        }
    }

    pub fn busy(&self, cx: &App) -> bool {
        match &self.step {
            Step::Previewing => true,
            Step::Reviewing { flow, .. } => flow.read(cx).busy(),
            Step::Idle(_) => false,
        }
    }

    fn flow(&self) -> Option<&Entity<InstallFlow>> {
        match &self.step {
            Step::Reviewing { flow, .. } => Some(flow),
            _ => None,
        }
    }

    fn open_candidates(&self, cx: &App) -> Vec<SkillfishCandidate> {
        self.candidates
            .read(cx)
            .last()
            .map(|all| all.iter().filter(|c| !c.installed).cloned().collect())
            .unwrap_or_default()
    }

    pub fn preview(&mut self, spec: String, window: &mut Window, cx: &mut Context<Self>) {
        if spec.is_empty() || self.busy(cx) || self.flow().is_some() {
            return;
        }
        self.step = Step::Previewing;
        self.asked += 1;
        let asked = self.asked;
        cx.notify();
        let project = self.place.project.clone();
        call_in(
            &self.services,
            move |c: Arc<RpcClient>| async move {
                c.preview_skill_install(project, SkillSourceInput::Url { url: spec })
                    .await
            },
            move |this: &mut Self, result, window, cx| {
                if this.asked != asked {
                    return;
                }
                this.step = match result {
                    Ok(preview) => this.review(preview, window, cx),
                    Err(e) => Step::Idle(Some(e)),
                };
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn review(
        &mut self,
        preview: SkillInstallPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Step {
        let flow = {
            let (services, place, refresh) = (
                self.services.clone(),
                self.place.clone(),
                self.refresh.clone(),
            );
            cx.new(|cx| InstallFlow::new(services, place, refresh, preview, Mode::Add, cx))
        };
        let events = cx.subscribe_in(
            &flow,
            window,
            |this, _, event: &FlowEvent, _, cx| match event {
                FlowEvent::Installed => cx.notify(),
                FlowEvent::PreviewAgain => {
                    this.step = Step::Idle(None);
                    cx.notify();
                }
            },
        );
        Step::Reviewing {
            flow,
            _events: events,
        }
    }

    fn done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(flow) = self.flow() else {
            return;
        };
        let flow = flow.read(cx);
        let Some(report) = flow.report() else {
            return;
        };
        cx.emit(AddEvent::Done {
            folder: flow.preview.name.clone(),
            scope: report.scope,
        });
        window.close_dialog(cx);
    }

    fn render_form(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let previewing = matches!(self.step, Step::Previewing);
        let link = self.link.read(cx).value().trim().to_string();
        let candidates = self.open_candidates(cx);
        let rows: Vec<AnyElement> = if self.importing {
            candidates
                .iter()
                .map(|c| {
                    let spec = c.spec.clone();
                    div()
                        .h(zpx(32.0))
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .px(zpx(4.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .typed(Type::Meta)
                                .text_color(t.ink)
                                .child(c.spec.clone()),
                        )
                        .child(badge(
                            if c.scope == SkillScope::Project {
                                "This project"
                            } else {
                                "Global"
                            },
                            Tone::Dim,
                            cx,
                        ))
                        .child(
                            Btn::new(
                                format!("skill-add-candidate:{}:{}", scope_key(c.scope), c.spec),
                                "Preview",
                            )
                            .small()
                            .disabled(previewing)
                            .render(
                                cx.listener(move |this, _, window, cx| {
                                    this.preview(spec.clone(), window, cx)
                                }),
                                cx,
                            ),
                        )
                        .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };
        let error = match &self.step {
            Step::Idle(Some(e)) => Some(error_note("skill-add-error", e, None, cx)),
            _ => None,
        };
        let import = (!candidates.is_empty()).then(|| {
            Btn::new(
                "skill-add-import",
                format!("Import from skillfish.json ({})", candidates.len()),
            )
            .render(
                cx.listener(|this, _, _, cx| {
                    this.importing = !this.importing;
                    cx.notify();
                }),
                cx,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(tracked(
                "skill-add-link",
                div().relative().child(text_input(&self.link, cx)),
            ))
            .when(!rows.is_empty(), |el| {
                el.child(div().flex().flex_col().gap(zpx(2.0)).children(rows))
            })
            .children(error)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().children(import))
                    .child(
                        div()
                            .flex()
                            .gap(zpx(8.0))
                            .child(
                                Btn::new("skill-add-cancel", "Cancel")
                                    .disabled(previewing)
                                    .render(
                                        cx.listener(|_, _, window, cx| window.close_dialog(cx)),
                                        cx,
                                    ),
                            )
                            .child(
                                Btn::new("skill-add-preview", "Preview")
                                    .primary()
                                    .busy(previewing)
                                    .disabled(link.is_empty())
                                    .render(
                                        cx.listener(|this, _, window, cx| {
                                            let spec =
                                                this.link.read(cx).value().trim().to_string();
                                            this.preview(spec, window, cx)
                                        }),
                                        cx,
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub fn dump(&self, cx: &App) -> Value {
        let (step, error) = match &self.step {
            Step::Idle(e) => ("idle", e.as_ref().map(|e| e.message.clone())),
            Step::Previewing => ("previewing", None),
            Step::Reviewing { .. } => ("reviewing", None),
        };
        json!({
            "step": step,
            "link": self.link.read(cx).value().to_string(),
            "error": error,
            "candidates": self.open_candidates(cx).iter().map(|c| c.spec.clone()).collect::<Vec<_>>(),
            "flow": self.flow().map(|f| f.read(cx).dump(cx)),
        })
    }
}

impl Render for AddSkill {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.step {
            Step::Reviewing { flow, .. } => {
                let done = flow.read(cx).report().is_some().then(|| {
                    div().flex().justify_end().child(
                        Btn::new("skill-add-done", "Done")
                            .primary()
                            .render(cx.listener(|this, _, window, cx| this.done(window, cx)), cx),
                    )
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(12.0))
                    .child(flow.clone())
                    .children(done)
                    .into_any_element()
            }
            _ => self.render_form(cx),
        };
        tracked("skill-add", div().relative().child(body))
    }
}

/// Opens `AddSkillDialog`; it can't close while a preview or the install is in flight.
pub fn open_add_dialog(add: Entity<AddSkill>, window: &mut Window, cx: &mut App) {
    let first = Rc::new(Cell::new(true));
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        if first.replace(false) {
            let link = add.read(cx).link.clone();
            link.read(cx).focus_handle(cx).focus(window, cx);
        }
        let busy = add.read(cx).busy(cx);
        sized(dialog, Size::Lg, window)
            .close_button(false)
            .title(hyprlayer_ui::dialog::title("Add skill"))
            .overlay_closable(!busy)
            .keyboard(!busy)
            .child(add.clone())
    });
}

/// `SkillReviewDialog`: closing it after the install finishes the review, before it cancels.
pub fn open_review_dialog(
    flow: Entity<InstallFlow>,
    library: WeakEntity<SkillLibrary>,
    window: &mut Window,
    cx: &mut App,
) {
    let title = match flow.read(cx).mode {
        Mode::Replace {
            restoring: true, ..
        } => "Restore skill",
        _ => "Update skill",
    };
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        let busy = flow.read(cx).busy();
        let finished = flow.read(cx).report().is_some();
        let closed = {
            let (library, flow) = (library.clone(), flow.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let done = flow.read(cx).report().is_some();
                let _ = library.update(cx, |l, cx| l.end_review(done, window, cx));
            }
        };
        let done = finished.then(|| {
            let library = library.clone();
            div().w_full().flex().justify_end().child(
                Btn::new("skill-review-done", "Done").primary().render(
                    move |_, window, cx| {
                        window.close_dialog(cx);
                        let _ = library.update(cx, |l, cx| l.end_review(true, window, cx));
                    },
                    cx,
                ),
            )
        });
        sized(dialog, Size::Lg, window)
            .close_button(false)
            .title(hyprlayer_ui::dialog::title(title))
            .overlay_closable(!busy)
            .keyboard(!busy)
            .on_close(closed)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(12.0))
                    .child(flow.clone())
                    .children(done),
            )
    });
}

/// The add dialog a skills.sh pick opens: the flow on its preview, then Done.
pub fn open_pick_dialog(
    flow: Entity<InstallFlow>,
    on_done: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let on_done = Rc::new(on_done);
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        let busy = flow.read(cx).busy();
        let done = flow.read(cx).report().is_some().then(|| {
            let on_done = on_done.clone();
            div().w_full().flex().justify_end().child(
                Btn::new("skill-pick-done", "Done").primary().render(
                    move |_, window, cx| {
                        window.close_dialog(cx);
                        on_done(window, cx);
                    },
                    cx,
                ),
            )
        });
        let closed = {
            let (flow, on_done) = (flow.clone(), on_done.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                if flow.read(cx).report().is_some() {
                    on_done(window, cx);
                }
            }
        };
        sized(dialog, Size::Lg, window)
            .close_button(false)
            .title(hyprlayer_ui::dialog::title("Add skill"))
            .overlay_closable(!busy)
            .keyboard(!busy)
            .on_close(closed)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(12.0))
                    .child(flow.clone())
                    .children(done),
            )
    });
}
