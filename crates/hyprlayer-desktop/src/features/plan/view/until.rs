//! Draft footer's "Build until met" scope picker, goal derivation and limit inputs.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, AppContext as _, Context, Entity, FontWeight, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::runtime::goals::DeriveGoalRequest;
use hyprlayer_models::{GoalCheck, GoalSource, GoalSpec, Stage};
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{compact as segmented, compact_segment as segment};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::PlanView;
use crate::error::UiError;
use crate::features::goals::sheet::Unit;
use crate::features::goals::{harness_label, permission_label, stage_permission, Launch};
use crate::features::plan::tracker::{PhaseState, Tracked, TrackedPhase};
use crate::format::plural;
use crate::plan_doc::{CheckGroup, RowKind};
use crate::query::{fetch, Query};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Build {
    Once,
    Until,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    All,
    Range,
    One,
}

impl Scope {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Range => "range",
            Self::One => "one",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Limit {
    Iterations,
    Budget,
    Minutes,
}

impl Limit {
    const ALL: [Limit; 3] = [Self::Iterations, Self::Budget, Self::Minutes];

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Iterations => "iterations",
            Self::Budget => "budget",
            Self::Minutes => "minutes",
        }
    }
}

type Derive = (
    DeriveGoalRequest,
    Entity<Query<DeriveGoalRequest, GoalSpec>>,
    Subscription,
);

type LimitInputs = Vec<(Limit, Entity<InputState>, Subscription)>;

/// The draft footer's "Build until met": a derived goal, approved and started in one click.
pub(super) struct Until {
    pub(super) scope: Scope,
    pub(super) from: String,
    pub(super) to: String,
    pub(super) one: String,
    pub(super) edits: HashMap<Limit, String>,
    /// Built for the derived spec's budget unit.
    pub(super) inputs: Option<(Unit, LimitInputs)>,
    pub(super) derive: Option<Derive>,
}

fn in_scope(labels: &[String], scope: Scope, from: &str, to: &str, one: &str) -> Vec<String> {
    match scope {
        Scope::All => Vec::new(),
        Scope::One => vec![one.to_string()],
        Scope::Range => {
            let at = |l: &str| labels.iter().position(|x| x == l);
            match (at(from), at(to)) {
                (Some(a), Some(b)) => labels[a.min(b)..=a.max(b)].to_vec(),
                _ => Vec::new(),
            }
        }
    }
}

/// The derived spec under the user's limit edits; `None` while an edit isn't a positive number.
fn with_limits(spec: &GoalSpec, edits: &HashMap<Limit, String>) -> Option<GoalSpec> {
    let mut spec = spec.clone();
    let usd = Unit::of_limits(&spec.limits) == Unit::Usd;
    for (limit, text) in edits {
        let n: f64 = text
            .trim()
            .parse()
            .ok()
            .filter(|n: &f64| n.is_finite() && *n > 0.0)?;
        match limit {
            Limit::Iterations if n.fract() == 0.0 && n <= f64::from(u32::MAX) => {
                spec.limits.max_iterations = n as u32
            }
            Limit::Budget if usd => spec.limits.max_cost_usd = Some(n),
            Limit::Budget if n.fract() == 0.0 && n <= f64::from(u32::MAX) => {
                spec.limits.max_tokens = Some(n as u32)
            }
            Limit::Minutes if (n * 60.0).round() <= f64::from(u32::MAX) => {
                spec.limits.max_active_secs = (n * 60.0).round() as u32
            }
            _ => return None,
        }
    }
    Some(spec)
}

fn limit_text(spec: &GoalSpec, limit: Limit) -> String {
    let l = &spec.limits;
    match limit {
        Limit::Iterations => l.max_iterations.to_string(),
        Limit::Budget => match (l.max_cost_usd, l.max_tokens) {
            (Some(usd), _) => usd.to_string(),
            (None, Some(tokens)) => tokens.to_string(),
            (None, None) => String::new(),
        },
        Limit::Minutes => {
            ((f64::from(l.max_active_secs) / 60.0 * 100.0).round() / 100.0).to_string()
        }
    }
}

pub(super) fn commands(spec: &GoalSpec) -> Vec<String> {
    spec.checks
        .iter()
        .filter_map(|c| match c {
            GoalCheck::Command { command, .. } => Some(command.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn manual_titles<'a>(phases: impl Iterator<Item = &'a TrackedPhase>) -> Vec<String> {
    phases
        .flat_map(|p| {
            p.rows
                .iter()
                .filter(|r| r.kind == RowKind::Check(Some(CheckGroup::Manual)))
                .map(|r| r.title.clone())
        })
        .collect()
}

impl PlanView {
    pub(super) fn set_build(&mut self, build: Build, window: &mut Window, cx: &mut Context<Self>) {
        self.build = build;
        let Some(tracked) = self.tracked(cx) else {
            return;
        };
        if build == Build::Until && self.until.is_none() {
            let labels: Vec<String> = tracked
                .phases
                .iter()
                .map(|p| p.label.clone())
                .filter(|l| !l.is_empty())
                .collect();
            let first = tracked
                .phases
                .iter()
                .find(|p| p.state != PhaseState::Done)
                .map(|p| p.label.clone())
                .filter(|l| !l.is_empty())
                .or_else(|| labels.first().cloned())
                .unwrap_or_default();
            self.until = Some(Until {
                scope: Scope::All,
                from: first.clone(),
                to: labels.last().cloned().unwrap_or_default(),
                one: first,
                edits: HashMap::new(),
                inputs: None,
                derive: None,
            });
        }
        self.follow_derive(window, cx);
        cx.notify();
    }

    pub(super) fn scope_phases(&self, tracked: &Tracked) -> Vec<String> {
        let Some(until) = &self.until else {
            return Vec::new();
        };
        let labels: Vec<String> = tracked
            .phases
            .iter()
            .map(|p| p.label.clone())
            .filter(|l| !l.is_empty())
            .collect();
        in_scope(&labels, until.scope, &until.from, &until.to, &until.one)
    }

    /// The derive follows the scope: a new request replaces the query and its subscription.
    pub(super) fn follow_derive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.build != Build::Until {
            return;
        }
        let Some(tracked) = self.tracked(cx) else {
            return;
        };
        if tracked.mode != crate::plan_doc::tracker::Mode::Draft {
            return;
        }
        let Some(settings) = self.services.app_settings(cx) else {
            return;
        };
        let request = DeriveGoalRequest {
            workstream_id: self.place.workstream.clone(),
            source: GoalSource::Plan,
            harness: Some(Launch::from_settings(Some(&settings)).harness),
            text: None,
            plan_path: Some(self.path.clone()),
            phases: self.scope_phases(&tracked),
            research_path: None,
            findings: Vec::new(),
        };
        let Some(until) = &self.until else {
            return;
        };
        let same = until
            .derive
            .as_ref()
            .is_some_and(|(r, _, _)| r.phases == request.phases && r.harness == request.harness);
        if same {
            self.ensure_inputs(window, cx);
            return;
        }
        let query = self.services.query(
            request.clone(),
            &[],
            fetch(|c: Arc<RpcClient>, r: DeriveGoalRequest| async move { c.derive_goal(r).await }),
            cx,
        );
        let observed = cx.observe_in(&query, window, |this, _, window, cx| {
            this.ensure_inputs(window, cx);
            cx.notify();
        });
        if let Some(until) = &mut self.until {
            until.derive = Some((request, query, observed));
        }
        #[cfg(test)]
        {
            self.derive_calls += 1;
        }
        self.ensure_inputs(window, cx);
    }

    pub(super) fn derived(&self, cx: &App) -> Option<(Option<GoalSpec>, Option<UiError>)> {
        let (_, query, _) = self.until.as_ref()?.derive.as_ref()?;
        let query = query.read(cx);
        Some((query.last().cloned(), query.error().cloned()))
    }

    pub(super) fn until_spec(&self, cx: &App) -> Option<GoalSpec> {
        let until = self.until.as_ref()?;
        let (derived, _) = self.derived(cx)?;
        with_limits(&derived?, &until.edits)
    }

    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(spec) = self.derived(cx).and_then(|(s, _)| s) else {
            return;
        };
        let Some(until) = &mut self.until else {
            return;
        };
        let unit = Unit::of_limits(&spec.limits);
        match &until.inputs {
            Some((built, _)) if *built == unit => return,
            // A re-derive for another harness changed the unit, so a budget edit no longer applies.
            Some(_) => {
                until.edits.remove(&Limit::Budget);
            }
            None => {}
        }
        let inputs = Limit::ALL
            .into_iter()
            .map(|limit| {
                let value = until
                    .edits
                    .get(&limit)
                    .cloned()
                    .unwrap_or_else(|| limit_text(&spec, limit));
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                let sub = cx.subscribe_in(
                    &input,
                    window,
                    move |this, input, event: &InputEvent, _, cx| {
                        if !matches!(event, InputEvent::Change) {
                            return;
                        }
                        let text = input.read(cx).value().to_string();
                        if let Some(until) = &mut this.until {
                            until.edits.insert(limit, text);
                        }
                        cx.notify();
                    },
                );
                (limit, input, sub)
            })
            .collect();
        until.inputs = Some((unit, inputs));
        #[cfg(test)]
        {
            self.input_builds += 1;
        }
    }

    pub(super) fn render_until(&self, tracked: &Tracked, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(until) = &self.until else {
            return div().into_any_element();
        };
        let labels: Vec<String> = tracked
            .phases
            .iter()
            .map(|p| p.label.clone())
            .filter(|l| !l.is_empty())
            .collect();
        let phases = self.scope_phases(tracked);
        let derived = self.derived(cx);
        let spec = self.until_spec(cx);
        let usd = derived
            .as_ref()
            .and_then(|(s, _)| s.as_ref())
            .is_none_or(|s| Unit::of_limits(&s.limits) == Unit::Usd);
        let launch = self.launch(cx);
        let manual = manual_titles(
            tracked
                .phases
                .iter()
                .filter(|p| phases.is_empty() || phases.contains(&p.label)),
        );
        let row = |label: &'static str, content: AnyElement| {
            div()
                .flex()
                .gap(zpx(12.0))
                .child(
                    div()
                        .w(zpx(72.0))
                        .flex_none()
                        .pt(zpx(3.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(content))
        };

        let scope = until.scope;
        let scope_seg =
            |id: &'static str, label: &'static str, s: Scope, cx: &mut Context<Self>| {
                segment(id, label, scope == s, cx)
                    .when(scope == s, |el| el.font_weight(FontWeight::SEMIBOLD))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(u) = &mut this.until {
                            u.scope = s;
                        }
                        this.follow_derive(window, cx);
                        cx.notify();
                    }))
            };
        let pick = |prefix: &'static str, current: &str, cx: &mut Context<Self>| {
            segmented(
                labels.iter().map(|l| {
                    let (l2, which) = (l.clone(), prefix);
                    segment(
                        format!("plan-{prefix}:{l}"),
                        format!("Phase {l}"),
                        current == l,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(u) = &mut this.until {
                            match which {
                                "from" => u.from = l2.clone(),
                                "to" => u.to = l2.clone(),
                                _ => u.one = l2.clone(),
                            }
                        }
                        this.follow_derive(window, cx);
                        cx.notify();
                    }))
                }),
                cx,
            )
        };
        let mut scope_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(8.0))
            .child(segmented(
                [
                    scope_seg("plan-scope:all", "All phases", Scope::All, cx),
                    scope_seg("plan-scope:range", "Phases", Scope::Range, cx),
                    scope_seg("plan-scope:one", "Phase", Scope::One, cx),
                ],
                cx,
            ));
        let (from, to, one) = (until.from.clone(), until.to.clone(), until.one.clone());
        match scope {
            Scope::Range => {
                scope_row = scope_row
                    .child(pick("from", &from, cx))
                    .child(div().typed(Type::Ui).text_color(t.ink_dim).child("–"))
                    .child(pick("to", &to, cx));
            }
            Scope::One => scope_row = scope_row.child(pick("one", &one, cx)),
            Scope::All => {}
        }

        let listed = spec.as_ref().map(commands).unwrap_or_default();
        let mut met = div().flex().flex_col().gap(zpx(4.0)).child(
            div().typed(Type::Ui).text_color(t.ink_2).child(format!(
                "Every in-scope automated command passes and every non-manual box is ticked{}",
                if listed.is_empty() { "." } else { ":" }
            )),
        );
        match (&derived, &spec) {
            (Some((_, Some(error))), _) => {
                met = met.child(
                    div()
                        .typed(Type::Body)
                        .text_color(t.bad_ink)
                        .child(error.message.clone()),
                )
            }
            (_, None) => {
                met = met.child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_4)
                        .child("Deriving…"),
                )
            }
            (_, Some(spec)) => {
                let start = self.sheet_request(phases.clone(), manual.clone(), Some(spec.clone()));
                let label = format!("Review {}", plural(listed.len(), "command"));
                met = met
                    .children(listed.iter().map(|command| {
                        div()
                            .typed(Type::Meta)
                            .text_color(t.ink)
                            .child(command.clone())
                    }))
                    .child(div().mt(zpx(6.0)).flex().child(track::tracked(
                        "plan-review",
                        button("plan-review", label, Variant::Subtle, cx).on_click(cx.listener(
                            move |this, _, _, cx| this.open_start_tab(start.clone(), cx),
                        )),
                    )));
            }
        }

        let limits = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(16.0))
            .children(
                until
                    .inputs
                    .iter()
                    .flat_map(|(_, inputs)| inputs.iter())
                    .map(|(limit, input, _)| {
                        let label = match limit {
                            Limit::Iterations => "Iterations",
                            Limit::Budget if usd => "Budget $",
                            Limit::Budget => "Tokens",
                            Limit::Minutes => "Active time",
                        };
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(6.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(label)
                            .child(track::tracked_with(
                                || format!("plan-limit:{}", limit.key()),
                                div()
                                    .relative()
                                    .w(zpx(72.0))
                                    .child(Input::new(input).typed(Type::Meta)),
                            ))
                            .when(*limit == Limit::Minutes, |el| el.child("min"))
                    }),
            );

        let agent = [
            Some(harness_label(launch.harness).to_string()),
            launch.model.clone(),
            (launch.harness != hyprlayer_models::Harness::Opencode).then(|| {
                let mode = launch
                    .permission
                    .unwrap_or_else(|| stage_permission(Stage::Implement));
                permission_label(mode).to_string()
            }),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let change_start = spec
            .as_ref()
            .map(|s| self.sheet_request(phases.clone(), manual.clone(), Some(s.clone())));
        let change = button("plan-change", "Change", Variant::Subtle, cx);
        let change = match change_start {
            Some(start) => change.on_click(
                cx.listener(move |this, _, _, cx| this.open_start_tab(start.clone(), cx)),
            ),
            None => change.opacity(0.5),
        };

        let go = button(
            "plan-approve-until",
            if self.starting {
                "Starting…"
            } else {
                "Approve & build until met"
            },
            Variant::Primary,
            cx,
        )
        .typed(Type::UiSm)
        .font_weight(FontWeight::SEMIBOLD);
        let go = match (&spec, self.building()) {
            (Some(spec), false) => {
                let spec = spec.clone();
                go.on_click(cx.listener(move |this, _, _, cx| this.approve_until(spec.clone(), cx)))
            }
            _ => go.opacity(0.5),
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .child(row("Scope", scope_row.into_any_element()))
            .child(row("Met when", met.into_any_element()));
        if !manual.is_empty() {
            let quoted: Vec<String> = manual.iter().map(|m| format!("\"{m}\"")).collect();
            col = col.child(div().typed(Type::Ui).text_color(t.ink_dim).child(format!(
                "Manual checks stay with you: {}",
                quoted.join(", ")
            )));
        }
        col.child(row("Limits", limits.into_any_element()))
            .child(row(
                "Agent",
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Ui)
                            .text_color(t.ink_2)
                            .child(agent),
                    )
                    .child(track::tracked("plan-change", change))
                    .into_any_element(),
            ))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .child(track::tracked("plan-approve-until", go)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{px, size, TestAppContext};

    use hyprlayer_core::docs::frontmatter::Frontmatter;
    use hyprlayer_core::index::{Area, DocMeta};
    use hyprlayer_core::runtime::library::Document;
    use hyprlayer_core::runtime::projects::{BootstrapResult, ConfigSummary};
    use hyprlayer_core::settings::AppSettings;
    use hyprlayer_models::{GoalLimits, GoalSpec};
    use hyprlayer_ui::theme;

    use super::*;
    use crate::connection::Connection;
    use crate::features::plan::view::Source;
    use crate::io::Io;
    use crate::services::Services;
    use crate::settings_store::Settings;
    use crate::tabs::kinds::TabPlace;
    use crate::tabs::tree::TabSpec;

    fn sample_spec() -> GoalSpec {
        GoalSpec {
            source: GoalSource::Plan,
            source_ref: Some("/tmp/plan.md".into()),
            source_phase: None,
            condition: "All checks pass".into(),
            work_prompt: "Implement".into(),
            checks: Vec::new(),
            limits: GoalLimits {
                max_iterations: 5,
                max_cost_usd: Some(2.5),
                max_tokens: None,
                max_active_secs: 600,
            },
        }
    }

    #[gpui::test]
    fn until_derive_and_inputs_run_on_transitions_not_render(cx: &mut TestAppContext) {
        let _dir = crate::test_support::TempDir::new("hl-plan-until-test");
        let paths = _dir.app_paths();
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);

        let services = cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let bootstrap = cx.new(|cx| {
                let mut q = Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                    connection.clone(),
                    io.clone(),
                    cx,
                );
                q.seed(
                    BootstrapResult {
                        config: ConfigSummary::Ready {
                            path: "/tmp/config.json".into(),
                            user: "tester".into(),
                            backend_kind: "git".into(),
                            configured: true,
                        },
                        projects: Vec::new(),
                        binaries: Vec::new(),
                        settings: AppSettings::default(),
                        default_repos_root: "/tmp".into(),
                    },
                    cx,
                );
                q
            });
            let workstreams = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_all_workstreams().await }),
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
                let mut s = Settings::new(bootstrap.clone(), connection.clone(), io.clone(), cx);
                s.seed(AppSettings::default(), cx);
                s
            });
            Services::new(
                connection,
                io,
                bootstrap,
                workstreams,
                sessions,
                ptys,
                settings,
            )
        });

        let place = TabPlace {
            workstream: "ws-1".into(),
            project: "/tmp/proj".into(),
            tab: u32::MAX,
            spec: TabSpec::default(),
        };
        let (view, vcx) = cx.add_window_view(|window, cx| {
            PlanView::new(services.clone(), place, "/tmp/plan.md", None, window, cx)
        });

        let viewport = size(px(480.), px(700.));
        vcx.simulate_resize(viewport);

        // Seed a draft plan document.
        vcx.update(|_, cx| {
            let doc_query = match &view.read(cx).source {
                Source::Doc(q) => q.clone(),
                Source::Inline { .. } => panic!("expected doc source"),
            };
            doc_query.update(cx, |q, cx| {
                q.seed(
                    Document {
                        meta: DocMeta {
                            id: "plan-1".into(),
                            rel_path: "/tmp/plan.md".into(),
                            project: Some("demo".into()),
                            area: Area::Shared,
                            scope: "shared".into(),
                            profile: None,
                            backend: "git".into(),
                            fm: Frontmatter::default(),
                            fm_warnings: Vec::new(),
                            excerpt: String::new(),
                            mtime_ms: 1.0,
                            size_bytes: 64.0,
                            unread: false,
                            agent: None,
                        },
                        content:
                            "---\nstatus: draft\n---\n# Plan\n\n## Phase 1: Setup\n- [ ] Task A\n"
                                .into(),
                        mtime_ms: 1.0,
                        body: "# Plan\n\n## Phase 1: Setup\n- [ ] Task A\n".into(),
                        frontmatter: Some("status: draft".into()),
                        fm_error: None,
                        fm_keys: vec!["status".into()],
                    },
                    cx,
                );
            });
        });

        // Switch to Build::Until via event handler -> creates derive query once.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.set_build(Build::Until, window, cx));
        });
        assert_eq!(view.read_with(vcx, |v, _| v.derive_calls), 1);
        assert_eq!(view.read_with(vcx, |v, _| v.input_builds), 0);

        // Deliver a derived spec -> observer creates the 3 limit inputs once.
        vcx.update(|_, cx| {
            let derive_query = view
                .read(cx)
                .until
                .as_ref()
                .and_then(|u| u.derive.as_ref())
                .map(|(_, q, _)| q.clone())
                .expect("derive query created in set_build");
            derive_query.update(cx, |q, cx| q.seed(sample_spec(), cx));
        });
        assert_eq!(view.read_with(vcx, |v, _| v.derive_calls), 1);
        assert_eq!(view.read_with(vcx, |v, _| v.input_builds), 1);

        // Repeated renders must not re-run follow_derive or ensure_inputs.
        for _ in 0..5 {
            vcx.refresh().unwrap();
        }
        assert_eq!(view.read_with(vcx, |v, _| v.derive_calls), 1);
        assert_eq!(view.read_with(vcx, |v, _| v.input_builds), 1);
    }
}
