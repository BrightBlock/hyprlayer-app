//! The `plan` tab: `PlanAside` and `PlanPanel` over one thoughts plan. Opening or reading it
//! never writes; approve, until-met and a manual check-off are the only writes, each a click.

mod actions;
mod phases;
mod until;

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, Context, Entity, FontWeight, Global, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, WeakEntity, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::runtime::library::Document;
use hyprlayer_models::{Goal, GoalDetail, GoalStatus, SessionState, Stage};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use self::until::{commands, Build, Until};
use super::doc::{self, CheckGroup, PlanDoc, RowKind};
use super::tracker::{
    self, approval, phase_line, progress_label, Approval, Mode, PhaseState, Signal, Tracked,
};
use super::widgets::error_note;
use crate::error::UiError;
use crate::events::Topic;
use crate::features::goals::checks::{command_outcomes, criterion_outcome, CommandOutcome};
use crate::features::goals::Launch;
use crate::features::session::model::SessionModel;
use crate::features::session::rows::{self, Plan};
use crate::features::session::transcript::Transcript;
use crate::query::{fetch, Query};
use crate::seams::{new_plan_lifecycle, PlanLifecycle};
use crate::services::Services;
use crate::tabs::kinds::TabPlace;

/// The last few plan docs read, newest first: a rebuilt panel starts from its copy, as
/// react-query's cache gives `usePlan` the doc on the frame a tab switch remounts it.
#[derive(Default)]
struct ReadDocs(Vec<(String, Document)>);

impl Global for ReadDocs {}

const READ_DOCS: usize = 8;

fn remember(path: &str, doc: Document, cx: &mut App) {
    let docs = &mut cx.default_global::<ReadDocs>().0;
    docs.retain(|(p, _)| p != path);
    docs.insert(0, (path.to_string(), doc));
    docs.truncate(READ_DOCS);
}

fn recall(path: &str, cx: &App) -> Option<Document> {
    (cx.try_global::<ReadDocs>()?.0.iter())
        .find(|(p, _)| p == path)
        .map(|(_, doc)| doc.clone())
}

type DocQuery = Entity<Query<String, Document>>;
type GoalQuery = Entity<Query<String, GoalDetail>>;

/// What `reparse` reads: a plan doc's query, or the session whose transcript holds the inline plan
/// it presented, which no `get_doc` can fetch. Both handles are weak, since the aside outlives a
/// closed tab.
enum Source {
    Doc(DocQuery),
    Inline {
        model: WeakEntity<SessionModel>,
        transcript: WeakEntity<Transcript>,
    },
}

impl Source {
    fn doc(&self) -> Option<&DocQuery> {
        match self {
            Self::Doc(query) => Some(query),
            Self::Inline { .. } => None,
        }
    }

    fn inline(&self) -> bool {
        matches!(self, Self::Inline { .. })
    }
}

pub struct PlanView {
    services: Services,
    place: TabPlace,
    /// A doc plan's path, and `""` for an inline plan, which `parsePlanDoc` takes as its path.
    path: String,
    source: Source,
    goals: Entity<Query<String, Vec<Goal>>>,
    plan: Option<PlanDoc>,
    parsed: Option<u64>,
    build: Build,
    until: Option<Until>,
    /// The live goal's detail, for each check's last outcome.
    goal: Option<(String, GoalQuery, Subscription)>,
    /// Phases flipped from their default, reset when the current phase moves.
    flipped: BTreeSet<String>,
    epoch: Option<(Mode, Option<usize>)>,
    completed_flipped: bool,
    manual_collapsed: bool,
    approving: bool,
    starting: bool,
    /// The doc's mtime when a build launched: approval stays off until the doc changes.
    launched: Option<f64>,
    checking: BTreeSet<String>,
    error: Option<UiError>,
    /// Validate, review and ship once an implement session builds this plan.
    lifecycle: Option<Box<dyn PlanLifecycle>>,
    #[cfg(test)]
    derive_calls: usize,
    #[cfg(test)]
    input_builds: usize,
    _subscriptions: Vec<Subscription>,
}

pub(super) fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

impl PlanView {
    pub(in crate::features::plan) fn new(
        services: Services,
        place: TabPlace,
        path: &str,
        inline: Option<Entity<Transcript>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let key = path.to_string();
        // An inline plan is parsed with no path, as `usePlan` parses it.
        let path = match inline {
            Some(_) => String::new(),
            None => path.to_string(),
        };
        // Reparse follows the session model, not its transcript, which notifies on every scroll.
        let (source, reparse) = match inline {
            Some(transcript) => {
                let model = transcript.read(cx).model().clone();
                let reparse = cx.observe_in(&model, window, |this, _, window, cx| {
                    this.reparse(window, cx)
                });
                let source = Source::Inline {
                    model: model.downgrade(),
                    transcript: transcript.downgrade(),
                };
                (source, reparse)
            }
            None => {
                let doc = services.query(
                    path.clone(),
                    &[Topic::Docs],
                    fetch(|c: Arc<RpcClient>, path: String| async move { c.get_doc(path).await }),
                    cx,
                );
                if let Some(read) = recall(&path, cx) {
                    doc.update(cx, |q, cx| q.set(read, cx));
                }
                let reparse =
                    cx.observe_in(&doc, window, |this, _, window, cx| this.reparse(window, cx));
                (Source::Doc(doc), reparse)
            }
        };
        let goals = services.scoped_query(
            place.workstream.clone(),
            &[Topic::Goals],
            crate::events::for_workstream(place.workstream.clone()),
            fetch(
                |c: Arc<RpcClient>, ws: String| async move { c.list_goals(Some(ws), true).await },
            ),
            cx,
        );
        let lifecycle = new_plan_lifecycle(services.clone(), place.clone(), key, cx);
        let weak_self = cx.weak_entity();
        let mut subscriptions = vec![
            reparse,
            // Not from render: a panel off screen still follows its goal.
            cx.observe(&goals, |this, _, cx| {
                this.follow_goal(cx);
                cx.notify();
            }),
            cx.observe_in(&services.settings, window, |this, _, window, cx| {
                this.follow_derive(window, cx);
                cx.notify();
            }),
            cx.observe_in(&services.workstreams, window, |this, _, window, cx| {
                this.sync_epoch(cx);
                this.follow_derive(window, cx);
                cx.notify();
            }),
            cx.observe_in(&services.sessions, window, |this, _, window, cx| {
                this.sync_epoch(cx);
                this.follow_derive(window, cx);
                cx.notify();
            }),
        ];
        if let Some(l) = &lifecycle {
            subscriptions.push(l.observe(
                std::rc::Rc::new(move |cx| {
                    let _ = weak_self.update(cx, |_, cx| cx.notify());
                }),
                cx,
            ));
        }
        let mut view = Self {
            services,
            place,
            path,
            source,
            goals,
            plan: None,
            parsed: None,
            build: Build::Once,
            until: None,
            goal: None,
            flipped: BTreeSet::new(),
            epoch: None,
            completed_flipped: false,
            manual_collapsed: false,
            approving: false,
            starting: false,
            launched: None,
            checking: BTreeSet::new(),
            error: None,
            lifecycle,
            #[cfg(test)]
            derive_calls: 0,
            #[cfg(test)]
            input_builds: 0,
            _subscriptions: subscriptions,
        };
        // A quiet session's model may never notify again; `usePlan` parses at render.
        view.reparse(window, cx);
        view
    }

    /// The inline plan's newest revision, which carries both its text and the card to jump to.
    fn inline_plan(&self, cx: &App) -> Option<Plan> {
        let Source::Inline { model, .. } = &self.source else {
            return None;
        };
        (model.upgrade()?.read(cx).entry())
            .and_then(|e| rows::session_plan(&e.view.items, e.stage))
            .filter(|plan| plan.key == rows::INLINE_PLAN_KEY)
    }

    /// Once per distinct content, so a render never parses.
    fn reparse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let content = match &self.source {
            Source::Doc(doc) => (doc.read(cx).last().cloned()).map(|d| {
                let content = d.content.clone();
                remember(&self.path, d, cx);
                content
            }),
            Source::Inline { .. } => self.inline_plan(cx).and_then(|plan| plan.text),
        };
        let parsed = content.and_then(|content| {
            let stamp = doc::stamp(&content);
            (self.parsed != Some(stamp)).then(|| (stamp, doc::parse(&content, &self.path)))
        });
        if let Some((stamp, plan)) = parsed {
            self.parsed = Some(stamp);
            self.plan = Some(plan);
            self.sync_epoch(cx);
            self.follow_derive(window, cx);
        }
        cx.notify();
    }

    fn sync_epoch(&mut self, cx: &App) {
        if let Some(tracked) = self.tracked(cx) {
            let epoch = (tracked.mode, tracked.current_phase);
            if self.epoch != Some(epoch) {
                self.epoch = Some(epoch);
                self.flipped.clear();
                self.completed_flipped = false;
            }
        }
    }

    /// The doc read's failure; an inline plan reads nothing, so it has none.
    fn doc_error(&self, cx: &App) -> Option<String> {
        (self.source.doc()?.read(cx).error()).map(|e| e.message.clone())
    }

    /// Only an indexed thoughts doc may be written; an inline plan is not ours to edit.
    fn indexed(&self, cx: &App) -> bool {
        self.source
            .doc()
            .and_then(|doc| doc.read(cx).last())
            .is_some_and(|d| !d.meta.backend.is_empty())
    }

    fn signal(&self, cx: &App) -> Signal {
        let ws = &self.place.workstream;
        let stage = self
            .services
            .workstreams
            .read(cx)
            .last()
            .and_then(|l| l.iter().find(|w| &w.item.id == ws).map(|w| w.item.stage));
        // The plan's own session is G7's; until then only a plan-stage session can be writing it.
        let busy = self.services.sessions.read(cx).last().is_some_and(|l| {
            l.iter().any(|a| {
                &a.workstream.id == ws
                    && a.session.stage == Stage::Plan
                    && (a.session.working
                        || matches!(
                            a.session.state,
                            SessionState::Starting
                                | SessionState::AwaitingPermission
                                | SessionState::AwaitingQuestion
                        ))
            })
        });
        Signal { stage, busy }
    }

    fn tracked(&self, cx: &App) -> Option<Tracked> {
        self.plan
            .as_ref()
            .map(|p| tracker::track(p, self.signal(cx)))
    }

    /// One build at a time, whichever button started it.
    fn building(&self) -> bool {
        self.approving || self.starting
    }

    fn doc_mtime(&self, cx: &App) -> Option<f64> {
        (self.source.doc()?.read(cx).last()).map(|d| d.mtime_ms)
    }

    fn latched(&self, cx: &App) -> bool {
        self.launched.is_some() && self.launched == self.doc_mtime(cx)
    }

    /// Hidden while latched, so no second click builds before the activation re-reads. An inline
    /// plan's own approval, `approvalFor`'s message branch, is G7's.
    fn approve_state(&self, tracked: &Tracked, cx: &App) -> Approval {
        match tracked.mode {
            Mode::Draft if !self.latched(cx) && !self.source.inline() => {
                let status = self.plan.as_ref().and_then(|p| p.status.as_deref());
                approval(self.indexed(cx), status, self.signal(cx))
            }
            _ => Approval::Hidden,
        }
    }

    fn latch(&mut self, cx: &App) {
        self.launched = self.doc_mtime(cx);
    }

    fn launch(&self, cx: &App) -> Launch {
        let settings = self.services.app_settings(cx);
        Launch::from_settings(settings.as_ref())
    }

    fn live_goal<'a>(&self, cx: &'a App) -> Option<&'a Goal> {
        self.goals.read(cx).last()?.iter().find(|g| {
            matches!(g.status, GoalStatus::Running | GoalStatus::Paused)
                && g.source_ref.as_deref() == Some(self.path.as_str())
        })
    }

    /// The detail follows the plan's live goal, and goes with it.
    fn follow_goal(&mut self, cx: &mut Context<Self>) {
        let live = self.live_goal(cx).map(|g| g.id.clone());
        if self.goal.as_ref().map(|(id, _, _)| id) == live.as_ref() {
            return;
        }
        self.goal = live.map(|id| {
            let query = self.services.scoped_query(
                id.clone(),
                &[Topic::Goals],
                crate::events::for_goal(id.clone()),
                fetch(|c: Arc<RpcClient>, id: String| async move { c.get_goal(id).await }),
                cx,
            );
            let observed = cx.observe(&query, |_, _, cx| cx.notify());
            (id, query, observed)
        });
    }

    fn outcomes(&self, cx: &App) -> Vec<CommandOutcome> {
        self.goal
            .as_ref()
            .and_then(|(_, q, _)| q.read(cx).last())
            .map(command_outcomes)
            .unwrap_or_default()
    }

    /// `HEADER_BUTTON`: "Open in Library" for an indexed doc, else "Open file".
    fn header_action(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let label = if self.indexed(cx) {
            "Open in Library"
        } else {
            "Open file"
        };
        tracked_div(
            "plan-open-doc",
            div()
                .id("plan-open-doc")
                .relative()
                .flex_none()
                .h(zpx(26.0))
                .px(zpx(8.0))
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .rounded(zpx(3.0))
                .border_1()
                .border_color(t.edge)
                .cursor_pointer()
                .typed(Type::UiSm)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink_2)
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .on_click(cx.listener(|this, _, window, cx| this.open_doc(window, cx)))
                .child(label)
                .child(icon(Key::External, Size::Xs)),
        )
    }

    pub fn dump(&self, cx: &App) -> Value {
        // An inline plan has no file, and so none of the affordances that name one.
        let file = match self.source.inline() {
            true => Value::Null,
            false => json!(doc::basename(&self.path)),
        };
        let Some(plan) = &self.plan else {
            return json!({
                "file": file,
                "mode": null,
                "error": self.doc_error(cx),
            });
        };
        let tracked = tracker::track(plan, self.signal(cx));
        let approve = self.approve_state(&tracked, cx);
        let outcomes = self.outcomes(cx);
        let mounted = tracked.mode == Mode::Tracking
            && self.lifecycle.as_ref().is_some_and(|l| l.mounted(cx));
        let stage_badge = mounted
            .then(|| self.lifecycle.as_ref().and_then(|l| l.badge(&tracked, cx)))
            .flatten()
            .map(|b| b.label);
        let phases: Vec<Value> = tracked
            .phases
            .iter()
            .enumerate()
            .map(|(i, p)| {
                json!({
                    "label": p.label,
                    "name": p.name,
                    "state": p.state.as_str(),
                    "collapsed": self.phase_collapsed(i, p, &tracked),
                    "rows": p.rows.iter().map(|r| json!({
                        "outcome": match r.kind {
                            RowKind::Check(group) => criterion_outcome(&r.title, group == Some(CheckGroup::Manual), &outcomes)
                                .map(|o| o.outcome.as_str()),
                            RowKind::Task => None,
                        },
                        "key": r.key,
                        "title": r.title,
                        "state": r.state.as_str(),
                        "check": match r.kind {
                            RowKind::Task => Value::Null,
                            RowKind::Check(group) => json!(group.map_or("none", CheckGroup::as_str)),
                        },
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let until = self
            .until
            .as_ref()
            .filter(|_| self.build == Build::Until)
            .map(|u| {
                let derived = self.derived(cx);
                let spec = self.until_spec(cx);
                json!({
                    "scope": u.scope.as_str(),
                    "phases": self.scope_phases(&tracked),
                    "derived": derived.as_ref().is_some_and(|(s, _)| s.is_some()),
                    "commands": spec.as_ref().map(commands),
                    "limits": spec.as_ref().map(|s| json!({
                        "iterations": s.limits.max_iterations,
                        "costUsd": s.limits.max_cost_usd,
                        "tokens": s.limits.max_tokens,
                        "activeSecs": s.limits.max_active_secs,
                    })),
                    "error": derived.and_then(|(_, e)| e).map(|e| e.message),
                })
            });
        json!({
            "file": file,
            "mode": match tracked.mode { Mode::Draft => "draft", Mode::Tracking => "tracking" },
            "title": plan.title,
            "status": plan.status,
            "indexed": self.indexed(cx),
            "phases": phases,
            "progress": [tracked.progress.0, tracked.progress.1],
            "progressLabel": progress_label(&tracked),
            "phaseLine": phase_line(&tracked),
            "badge": (tracked.mode == Mode::Tracking).then_some(stage_badge.unwrap_or(if tracked.all_done { "Done" } else { "Build" })),
            "lifecycle": if mounted {
                self.lifecycle
                    .as_ref()
                    .map_or(Value::Null, |l| l.dump(&tracked, cx))
            } else {
                Value::Null
            },
            "openManual": tracked.open_manual.iter().map(|o| o.key.clone()).collect::<Vec<_>>(),
            "approve": match approve {
                Approval::Hidden => Value::Null,
                Approval::Ready => json!({ "shown": true, "blocked": null }),
                Approval::Blocked(reason) => json!({ "shown": true, "blocked": reason }),
            },
            "buildMode": match self.build { Build::Once => "once", Build::Until => "until" },
            "until": until,
            "goalAction": self.goal_action(&tracked, cx).map(|(label, _)| label),
            "phaseActions": if self.phase_actions(&tracked, cx) {
                tracked.phases.iter().filter(|p| p.state != PhaseState::Done).map(|p| p.label.clone()).collect::<Vec<_>>()
            } else {
                Vec::new()
            },
            "busy": {
                "approving": self.approving,
                "starting": self.starting,
                "checking": self.checking.iter().collect::<Vec<_>>(),
            },
            "error": self.error.as_ref().map(|e| e.message.clone()),
        })
    }
}

pub(super) fn tracked_div<E: gpui::ParentElement + gpui::Styled>(id: &str, el: E) -> E {
    track::tracked(SharedString::from(id.to_string()), el)
}

pub(super) fn header_button(
    id: &str,
    label: impl Into<SharedString>,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    header_icon_button(id, Key::Goal, label, cx)
}

fn header_icon_button(
    id: &str,
    key: Key,
    label: impl Into<SharedString>,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let t = tokens(cx);
    div()
        .id(SharedString::from(id.to_string()))
        .relative()
        .flex_none()
        .h(zpx(24.0))
        .px(zpx(8.0))
        .flex()
        .items_center()
        .gap(zpx(6.0))
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.edge)
        .cursor_pointer()
        .typed(Type::UiSm)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.ink_2)
        .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
        .child(icon(key, Size::Xs))
        .child(label.into())
}

impl Render for PlanView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(tracked) = self.tracked(cx) else {
            let error = self.doc_error(cx);
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(t.panel)
                .typed(if error.is_some() {
                    Type::Body
                } else {
                    Type::Ui
                })
                .text_color(t.ink_4)
                .child(error.unwrap_or_else(|| "Loading the plan…".to_string()))
                .into_any_element();
        };
        let approve = self.approve_state(&tracked, cx);
        let goal_action = self.goal_action(&tracked, cx).map(|(label, request)| {
            let tab = request.tab();
            tracked_div(
                "plan-goal-action",
                header_button("plan-goal-action", label, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_tab(tab.clone(), cx))),
            )
        });
        // `PlanAside`'s header action: an inline plan has no file to open, so it points at the
        // card in the chat instead.
        // The source alone, since a parsed plan is what got us past the early return: reading the
        // revision here would walk the transcript again on every streaming delta.
        let show_in_chat = self.source.inline().then(|| {
            tracked_div(
                "plan-show-in-chat",
                header_icon_button("plan-show-in-chat", Key::Chat, "Show in chat", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.show_in_chat(cx))),
            )
        });
        let header = div()
            .h(zpx(38.0))
            .flex_none()
            .px(zpx(14.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .border_b_1()
            .border_color(t.edge)
            .child(div().text_color(t.ink_4).child(icon(Key::Doc, Size::Sm)))
            .child(
                div()
                    .typed(Type::Ui)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child("Plan"),
            )
            .child(div().flex_1())
            .children(goal_action)
            // `headerAction`: an inline plan's is "Show in chat", any other's opens the doc.
            .map(|el| match show_in_chat {
                Some(show) => el.child(show),
                None => el.child(self.header_action(cx)),
            });
        let error = self.error.as_ref().map(|e| {
            error_note(
                "plan-error",
                e,
                cx.listener(|this, _, _, cx| {
                    this.error = None;
                    cx.notify();
                }),
                cx,
            )
        });
        let content = match tracked.mode {
            Mode::Draft => self.render_draft(&tracked, cx),
            Mode::Tracking => self.render_tracking(&tracked, cx),
        };
        let footer =
            (tracked.mode == Mode::Draft).then(|| self.render_footer(&tracked, approve, cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.panel)
            .child(header)
            .children(error)
            .child(
                div()
                    .id("plan-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(content),
            )
            .children(footer)
            .into_any_element()
    }
}
