//! Goals (`GoalsSettings.tsx`): a new goal's limits and its evaluator model.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Window, div,
};
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::settings::{AppSettings, GoalSettings};
use hyprlayer_ui::scale::zpx;
use serde_json::{Map, Value, json};

use super::models;
use super::ui::{self, Committed, Field, Spin, pick};
use super::{Ctx, Tab, live_features};
use crate::query::Query;

#[derive(Clone, Copy)]
enum Limit {
    Iterations,
    Budget,
    Tokens,
    Minutes,
}

impl Limit {
    const ALL: [Self; 4] = [Self::Iterations, Self::Budget, Self::Tokens, Self::Minutes];

    fn id(self) -> &'static str {
        match self {
            Self::Iterations => "iterations",
            Self::Budget => "budget",
            Self::Tokens => "tokens",
            Self::Minutes => "minutes",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Iterations => "Iterations",
            Self::Budget => "Budget ($)",
            Self::Tokens => "Tokens (Codex, Antigravity)",
            Self::Minutes => "Active minutes",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::Iterations => "Rounds before a goal stops for you.",
            Self::Budget => "For Claude and OpenCode goals.",
            Self::Tokens => "New input and output tokens.",
            Self::Minutes => "Raise it to resume a stopped goal.",
        }
    }

    /// As stored: minutes are saved as whole seconds.
    fn stored(self, g: &GoalSettings) -> f64 {
        match self {
            Self::Iterations => g.max_iterations.into(),
            Self::Budget => g.max_cost_usd,
            Self::Tokens => g.max_tokens.into(),
            Self::Minutes => g.max_active_secs.into(),
        }
    }

    fn shown(self, stored: f64) -> String {
        match self {
            Self::Minutes => (stored / 60.0).to_string(),
            _ => stored.to_string(),
        }
    }

    fn spin(self) -> Spin {
        let (min, max, step, whole) = match self {
            Self::Iterations => (1.0, 200.0, 1.0, true),
            Self::Budget => (0.01, f64::INFINITY, 0.01, false),
            Self::Tokens => (1.0, u32::MAX.into(), 1.0, true),
            Self::Minutes => (1.0, 2880.0, 1.0, false),
        };
        Spin {
            min,
            max,
            step,
            whole,
        }
    }

    /// The stored value `text` asks for, or `None` when it's out of range.
    fn parse(self, text: &str) -> Option<f64> {
        let n = text.trim().parse::<f64>().ok().filter(|n| n.is_finite())?;
        let spin = self.spin();
        let fits = spin.holds(n) && (!spin.whole || n.fract() == 0.0);
        match self {
            Self::Iterations | Self::Tokens => fits.then_some(n),
            // Any positive amount may be typed; only the arrows stop at a cent.
            Self::Budget => (n > 0.0).then_some(n),
            Self::Minutes => fits.then(|| (n * 60.0).round()),
        }
    }

    fn set(self, g: &mut GoalSettings, n: f64) {
        match self {
            Self::Iterations => g.max_iterations = n as u32,
            Self::Budget => g.max_cost_usd = n,
            Self::Tokens => g.max_tokens = n as u32,
            Self::Minutes => g.max_active_secs = n as u32,
        }
    }
}

pub struct Goals {
    ctx: Ctx,
    fields: [(Limit, Entity<Field>); 4],
    probe: Entity<Query<(), ClaudeProbe>>,
    catalog: Entity<Query<(), OpencodeCatalog>>,
}

impl Goals {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let goals = ctx.settings.read(cx).view().map(|s| s.goals);
        let fields = Limit::ALL.map(|limit| {
            let shown = goals
                .as_ref()
                .map(|g| limit.shown(limit.stored(g)))
                .unwrap_or_default();
            let field = cx.new(|cx| Field::new(&shown, "", false, window, cx));
            cx.subscribe_in(
                &field,
                window,
                move |this, field, Committed(text), window, cx| {
                    this.commit(limit, field, text, window, cx)
                },
            )
            .detach();
            (limit, field)
        });
        cx.observe_in(&ctx.settings, window, |this, _, window, cx| {
            this.follow(window, cx);
            cx.notify();
        })
        .detach();
        Self {
            ctx: ctx.clone(),
            fields,
            probe: crate::catalog::claude_probe(&ctx.connection, &ctx.io, cx),
            catalog: crate::catalog::opencode_catalog(&ctx.connection, &ctx.io, cx),
        }
    }

    fn goals(&self, cx: &App) -> Option<GoalSettings> {
        self.ctx.settings.read(cx).view().map(|s| s.goals)
    }

    /// Fields without a draft follow the saved values, including a failed write's rollback.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(goals) = self.goals(cx) else {
            return;
        };
        for (limit, field) in &self.fields {
            let shown = limit.shown(limit.stored(&goals));
            field.update(cx, |f, cx| f.sync(&shown, window, cx));
        }
    }

    fn commit(
        &mut self,
        limit: Limit,
        field: &Entity<Field>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(goals) = self.goals(cx) else {
            field.update(cx, |f, cx| f.revert(window, cx));
            return;
        };
        let stored = limit.stored(&goals);
        let next = limit.parse(text).filter(|n| *n != stored);
        // The field shows the canonical text for what it saves, or snaps back.
        let shown = limit.shown(next.unwrap_or(stored));
        field.update(cx, |f, cx| {
            f.sync(&shown, window, cx);
            f.revert(window, cx);
        });
        if let Some(n) = next {
            self.ctx
                .settings
                .update(cx, |s, cx| s.save(move |a| limit.set(&mut a.goals, n), cx));
        }
    }

    fn evaluator_choices(&self, settings: &AppSettings, cx: &App) -> Vec<ui::Choice> {
        let features = live_features(&self.ctx.connection, cx);
        models::title_model_choices(
            self.probe.read(cx).last(),
            self.catalog.read(cx).last(),
            settings,
            settings.goals.evaluator_model.as_deref(),
            &features,
        )
    }
}

impl Render for Goals {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.ctx.settings.read(cx).view();
        let error = self.ctx.settings.read(cx).error.clone();
        let choices = view
            .as_ref()
            .map(|s| self.evaluator_choices(s, cx))
            .unwrap_or_default();
        let pinned = view.as_ref().and_then(|s| s.goals.evaluator_model.clone());
        let value = models::title_model_value(pinned.as_deref()).to_string();
        let settings = self.ctx.settings.clone();
        let evaluator = ui::select(
            "settings:goals:evaluator-model",
            &value,
            choices,
            view.is_none(),
            &self.ctx.menus,
            pick(move |v, _, cx| {
                let next = models::title_model_from_value(v);
                if next != pinned {
                    settings.update(cx, |s, cx| {
                        s.save(move |a| a.goals.evaluator_model = next.clone(), cx)
                    });
                }
            }),
            cx,
        );
        let rows = self.fields.iter().map(|(limit, field)| {
            let wide = matches!(limit, Limit::Tokens);
            ui::row(
                limit.title(),
                Some(limit.detail()),
                ui::number(
                    format!("settings:goals:{}", limit.id()),
                    field,
                    limit.spin(),
                    wide,
                    cx,
                ),
                cx,
            )
            .into_any_element()
        });
        let evaluator = ui::row(
            "Checker model",
            Some("Judges whether a goal's condition is met."),
            evaluator.w(zpx(190.0)),
            cx,
        );
        ui::card(cx)
            .child(ui::card_head(
                "Limits for new goals",
                Some("Running goals keep their limits."),
                cx,
            ))
            .when_some(error, |el, e| {
                el.child(div().mb(zpx(12.0)).child(ui::note(e.message, true, cx)))
            })
            .child(ui::rows(rows.chain([evaluator.into_any_element()]), cx))
    }
}

impl Tab for Goals {
    fn dump(&self, cx: &App) -> Value {
        let view = self.ctx.settings.read(cx).view();
        let choices = view
            .as_ref()
            .map(|s| self.evaluator_choices(s, cx))
            .unwrap_or_default();
        let fields: Map<String, Value> = self
            .fields
            .iter()
            .map(|(limit, field)| (limit.id().to_string(), field.read(cx).dump(cx)))
            .collect();
        json!({
            "goals": view.as_ref().map(|s| &s.goals),
            "fields": fields,
            "evaluatorModel": view.as_ref().map(|s| &s.goals.evaluator_model),
            "evaluatorChoices": choices.iter().map(|c| &c.value).collect::<Vec<_>>(),
            "error": self.ctx.settings.read(cx).error.as_ref().map(|e| &e.message),
        })
    }
}
