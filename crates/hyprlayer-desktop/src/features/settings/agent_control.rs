//! Agent access (`AgentControlSettings.tsx`): what agents may ask of the runtime, and the fan-out
//! limits. The Lead Engineer's defaults are on their own page (`lead.rs`).

use gpui::{
    div, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, WeakEntity, Window,
};
use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::AgentControlLevel;
use hyprlayer_ui::scale::zpx;
use serde_json::{json, Value};

use super::ui::{self, pick, Choice, Committed, Field, Spin};
use super::{Ctx, Tab};

const LEVELS: [(AgentControlLevel, &str); 3] = [
    (AgentControlLevel::Off, "Off"),
    (AgentControlLevel::Read, "Read"),
    (AgentControlLevel::Full, "Full"),
];

/// Every limit here is a whole number from 1 to 50.
const RANGE: Spin = Spin {
    min: 1.0,
    max: 50.0,
    step: 1.0,
    whole: true,
};

/// The integer fields.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Limit {
    Depth,
    Live,
    Hops,
}

impl Limit {
    const ALL: [Self; 3] = [Self::Depth, Self::Live, Self::Hops];

    fn id(self) -> &'static str {
        match self {
            Self::Depth => "max-depth",
            Self::Live => "max-live-children",
            Self::Hops => "max-agent-hops",
        }
    }

    fn get(self, a: &AppSettings) -> u32 {
        let c = &a.agent_control;
        match self {
            Self::Depth => c.max_depth,
            Self::Live => c.max_live_children,
            Self::Hops => c.max_agent_hops,
        }
    }

    fn set(self, a: &mut AppSettings, n: u32) {
        let c = &mut a.agent_control;
        match self {
            Self::Depth => c.max_depth = n,
            Self::Live => c.max_live_children = n,
            Self::Hops => c.max_agent_hops = n,
        }
    }
}

pub struct AgentControl {
    ctx: Ctx,
    this: WeakEntity<Self>,
    limits: Vec<(Limit, Entity<Field>)>,
    _subscriptions: Vec<Subscription>,
}

fn limit(text: &str) -> Option<u32> {
    text.trim()
        .parse()
        .ok()
        .filter(|n: &u32| RANGE.holds(f64::from(*n)))
}

impl AgentControl {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = ctx.settings.read(cx).view();
        let follow = cx.observe_in(&ctx.settings, window, |this, _, window, cx| {
            this.follow(window, cx);
            cx.notify();
        });
        let (limits, commits): (Vec<_>, Vec<_>) = Limit::ALL
            .into_iter()
            .map(|which| {
                let saved = view
                    .as_ref()
                    .map(|a| which.get(a).to_string())
                    .unwrap_or_default();
                let field = cx.new(|cx| Field::new(&saved, "", false, window, cx));
                let commit = cx.subscribe_in(
                    &field,
                    window,
                    move |this, _, Committed(text), window, cx| {
                        this.commit_limit(which, text, window, cx)
                    },
                );
                ((which, field), commit)
            })
            .unzip();
        Self {
            ctx: ctx.clone(),
            this: cx.weak_entity(),
            limits,
            _subscriptions: std::iter::once(follow).chain(commits).collect(),
        }
    }

    fn field(&self, which: Limit) -> &Entity<Field> {
        &self
            .limits
            .iter()
            .find(|(w, _)| *w == which)
            .expect("every limit has a field")
            .1
    }

    /// Fields follow the stored limits, reverting a failed write.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.ctx.settings.read(cx).view() else {
            return;
        };
        for (which, field) in &self.limits {
            let n = which.get(&view);
            field.update(cx, |f, cx| f.sync(&n.to_string(), window, cx));
        }
    }

    fn save(&mut self, patch: impl Fn(&mut AppSettings) + 'static, cx: &mut App) {
        self.ctx.settings.update(cx, |s, cx| s.save(patch, cx));
    }

    fn commit_limit(
        &mut self,
        which: Limit,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.ctx.settings.read(cx).view().map(|a| which.get(&a));
        let field = self.field(which).clone();
        match limit(text) {
            Some(n) if Some(n) != current => {
                self.save(move |a| which.set(a, n), cx);
                // The field's saved value becomes `n`, so a failed write reverts it.
                field.update(cx, |f, cx| f.sync(&n.to_string(), window, cx));
            }
            _ => field.update(cx, |f, cx| f.revert(window, cx)),
        }
    }
}

impl Render for AgentControl {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return div();
        };
        let error = store.error.as_ref().map(|e| e.message.clone());
        let current = a.agent_control.level;
        let this = self.this.clone();
        let access = ui::select(
            "settings:agent-control:access",
            current.as_str(),
            LEVELS
                .iter()
                .map(|(l, label)| Choice::new(l.as_str(), *label))
                .collect(),
            false,
            &self.ctx.menus,
            pick(move |v, _, cx| {
                let Some(level) = AgentControlLevel::try_parse(v).filter(|l| *l != current) else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    this.save(move |a| a.agent_control.level = level, cx)
                });
            }),
            cx,
        );
        let number = |title: &'static str, detail: &'static str, which: Limit| {
            ui::row(
                title,
                Some(detail),
                ui::number(
                    format!("settings:agent-control:{}", which.id()),
                    self.field(which),
                    RANGE,
                    false,
                    cx,
                ),
                cx,
            )
            .into_any_element()
        };
        div().child(
            ui::card(cx)
                .children(error.map(|e| div().mb(zpx(12.0)).child(ui::note(e, true, cx))))
                .child(ui::rows(
                    [
                        ui::row(
                            "Access",
                            Some("Read lets agents see other agents. Full also lets them start, message and stop them."),
                            access.w(zpx(120.0)),
                            cx,
                        )
                        .into_any_element(),
                        number("Max depth", "How deep agents can start agents.", Limit::Depth),
                        number("Max live agents", "Agents one agent can run at once.", Limit::Live),
                        number(
                            "Max message hops",
                            "Agent messages in a row before it waits for you.",
                            Limit::Hops,
                        ),
                    ],
                    cx,
                )),
        )
    }
}

impl Tab for AgentControl {
    fn dump(&self, cx: &App) -> Value {
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return Value::Null;
        };
        let c = &a.agent_control;
        let fields: serde_json::Map<String, Value> = self
            .limits
            .iter()
            .map(|(which, f)| (which.id().to_string(), f.read(cx).dump(cx)))
            .collect();
        json!({
            "level": c.level.as_str(),
            "maxDepth": c.max_depth,
            "maxLiveChildren": c.max_live_children,
            "maxAgentHops": c.max_agent_hops,
            "fields": fields,
            "saving": store.pending() > 0,
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}
