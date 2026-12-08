//! Agent control (`AgentControlSettings.tsx`): what agents may ask of the runtime, the fan-out
//! limits, and the Lead Engineer with its guardrails. Never writes `lead.remote_control`.

use std::collections::BTreeMap;

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    div, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::codex::{CodexModel, CodexProbe};
use hyprlayer_core::settings::{
    AppSettings, CodexSettings, GuardrailRule, LeadModelSettings, LeadPermissionMode,
    LeadRuleScope, LeadSettings,
};
use hyprlayer_models::{AgentControlLevel, Harness, LeadView, PermissionMode};
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::ui::{self, click, pick, Choice, Committed, Field, Spin};
use super::{Ctx, Tab};
use crate::catalog;
use crate::error::UiError;
use crate::features::lead::harness::{
    effective_harness, parse_lead_harness, LEAD_HARNESSES, SWITCH_NOTE,
};
use crate::query::Query;

const LEVELS: [(AgentControlLevel, &str); 3] = [
    (AgentControlLevel::Off, "Off"),
    (AgentControlLevel::Read, "Read"),
    (AgentControlLevel::Full, "Full"),
];

const MODES: [(PermissionMode, &str); 6] = [
    (PermissionMode::Default, "Ask each time"),
    (PermissionMode::AcceptEdits, "Accept edits"),
    (PermissionMode::Plan, "Plan only"),
    (PermissionMode::Auto, "Auto"),
    (PermissionMode::DontAsk, "Don't ask"),
    (PermissionMode::BypassPermissions, "Bypass permissions"),
];

const SCOPES: [(LeadRuleScope, &str, &str); 2] = [
    (
        LeadRuleScope::InheritAndFile,
        "inherit_and_file",
        "Inherit + file",
    ),
    (LeadRuleScope::InheritOnly, "inherit_only", "Inherit only"),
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
    LeadLive,
}

impl Limit {
    const ALL: [Self; 4] = [Self::Depth, Self::Live, Self::Hops, Self::LeadLive];

    fn id(self) -> &'static str {
        match self {
            Self::Depth => "max-depth",
            Self::Live => "max-live-children",
            Self::Hops => "max-agent-hops",
            Self::LeadLive => "lead:max-live-children",
        }
    }

    fn get(self, a: &AppSettings) -> Option<u32> {
        let c = &a.agent_control;
        match self {
            Self::Depth => Some(c.max_depth),
            Self::Live => Some(c.max_live_children),
            Self::Hops => Some(c.max_agent_hops),
            Self::LeadLive => c.lead.as_ref().map(|l| l.max_live_children),
        }
    }

    fn set(self, a: &mut AppSettings, n: u32) {
        let c = &mut a.agent_control;
        match self {
            Self::Depth => c.max_depth = n,
            Self::Live => c.max_live_children = n,
            Self::Hops => c.max_agent_hops = n,
            Self::LeadLive => {
                if let Some(lead) = c.lead.as_mut() {
                    lead.max_live_children = n;
                }
            }
        }
    }
}

struct RuleDraft {
    title: Entity<InputState>,
    text: Entity<InputState>,
    _changes: [Subscription; 2],
}

impl RuleDraft {
    fn values(&self, cx: &App) -> (String, String) {
        (
            self.title.read(cx).value().trim().to_string(),
            self.text.read(cx).value().trim().to_string(),
        )
    }
}

pub struct AgentControl {
    ctx: Ctx,
    this: WeakEntity<Self>,
    probe: Entity<Query<(), ClaudeProbe>>,
    codex: Option<Entity<Query<(), CodexProbe>>>,
    engine_error: Option<UiError>,
    limits: Vec<(Limit, Entity<Field>)>,
    draft: Option<RuleDraft>,
    /// The new rule's id while its save is in flight; the draft clears once it lands.
    adding: Option<String>,
    /// Tracks whether the latest save originated in the Lead Engineer card so inline errors stay local.
    error_in_lead: bool,
    _subscriptions: Vec<Subscription>,
}

fn limit(text: &str) -> Option<u32> {
    text.trim()
        .parse()
        .ok()
        .filter(|n: &u32| RANGE.holds(f64::from(*n)))
}

fn slashes(path: &str) -> String {
    path.replace('\\', "/")
}

fn basename(path: &str) -> String {
    let path = slashes(path);
    let path = path.trim_end_matches('/');
    path.rsplit('/').next().unwrap_or(path).to_string()
}

/// The codex Lead's models as `(value, label)`: its default first, then the user's selected
/// models, else the whole catalog.
fn codex_choices(codex: &CodexSettings, models: &[CodexModel]) -> Vec<(String, String)> {
    let default = codex
        .preferred_model()
        .map_or_else(|| "Default".to_string(), |id| format!("Default ({id})"));
    let ids: Vec<&String> = match codex.selected_models.is_empty() {
        true => models.iter().map(|m| &m.id).collect(),
        false => codex.selected_models.iter().collect(),
    };
    std::iter::once((String::new(), default))
        .chain(ids.into_iter().map(|id| (id.clone(), id.clone())))
        .collect()
}

fn scope_id(scope: LeadRuleScope) -> &'static str {
    SCOPES.iter().find(|s| s.0 == scope).map_or("", |s| s.1)
}

impl AgentControl {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = ctx.settings.read(cx).view();
        let follow = cx.observe_in(&ctx.settings, window, |this, _, window, cx| {
            this.follow(window, cx);
            cx.notify();
        });
        let leads = ctx.nav.upgrade().map(|nav| {
            let leads = nav.read(cx).leads.clone();
            cx.observe(&leads, |_, _, cx| cx.notify())
        });
        let (limits, commits): (Vec<_>, Vec<_>) = Limit::ALL
            .into_iter()
            .map(|which| {
                let saved = view
                    .as_ref()
                    .and_then(|a| which.get(a))
                    .map(|n| n.to_string())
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
        let subscriptions = std::iter::once(follow)
            .chain(leads)
            .chain(commits)
            .collect();
        Self {
            ctx: ctx.clone(),
            this: cx.weak_entity(),
            probe: crate::catalog::claude_probe(&ctx.connection, &ctx.io, cx),
            codex: None,
            engine_error: None,
            limits,
            draft: None,
            adding: None,
            error_in_lead: false,
            _subscriptions: subscriptions,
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

    /// Fields follow the stored limits (reverting a failed write); a landed rule clears its draft.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.ctx.settings.read(cx);
        let Some(view) = store.view() else {
            return;
        };
        let idle = store.pending() == 0;
        let stored = self
            .limits
            .iter()
            .filter_map(|(which, field)| which.get(&view).map(|n| (n, field)));
        for (n, field) in stored {
            field.update(cx, |f, cx| f.sync(&n.to_string(), window, cx));
        }
        if let Some(id) = self.adding.as_ref().filter(|_| idle) {
            let landed = view
                .agent_control
                .lead
                .as_ref()
                .is_some_and(|l| l.rules.iter().any(|r| &r.id == id));
            if landed {
                self.draft = None;
            }
            self.adding = None;
        }
    }

    fn save(&mut self, patch: impl Fn(&mut AppSettings) + 'static, cx: &mut App) {
        self.error_in_lead = false;
        self.ctx.settings.update(cx, |s, cx| s.save(patch, cx));
    }

    fn lead(&mut self, patch: impl Fn(&mut LeadSettings) + 'static, cx: &mut App) {
        self.error_in_lead = true;
        self.ctx.settings.update(cx, |s, cx| {
            s.save(
                move |a| {
                    if let Some(lead) = a.agent_control.lead.as_mut() {
                        patch(lead);
                    }
                },
                cx,
            )
        });
    }

    fn commit_limit(
        &mut self,
        which: Limit,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .ctx
            .settings
            .read(cx)
            .view()
            .and_then(|a| which.get(&a));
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

    fn open_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft.is_some() {
            return;
        }
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Title"));
        let text = cx
            .new(|cx| InputState::new(window, cx).placeholder("What the Lead does, or never does"));
        let changed =
            |_: &mut Self, _: Entity<InputState>, e: &InputEvent, cx: &mut Context<Self>| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            };
        let changes = [cx.subscribe(&title, changed), cx.subscribe(&text, changed)];
        title.read(cx).focus_handle(cx).focus(window, cx);
        self.draft = Some(RuleDraft {
            title,
            text,
            _changes: changes,
        });
        cx.notify();
    }

    fn add_rule(&mut self, cx: &mut Context<Self>) {
        let Some((title, text)) = self.draft.as_ref().map(|d| d.values(cx)) else {
            return;
        };
        if title.is_empty() || text.is_empty() || self.adding.is_some() {
            return;
        }
        let rule = GuardrailRule {
            id: uuid::Uuid::new_v4().to_string(),
            title,
            text,
            enabled: true,
        };
        self.adding = Some(rule.id.clone());
        self.lead(move |l| l.rules.push(rule.clone()), cx);
        cx.notify();
    }

    fn render_limits(&self, a: &AppSettings, error: Option<String>, cx: &App) -> gpui::Div {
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
        let number = |title: &'static str, which: Limit| {
            ui::row(
                title,
                None,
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
        ui::card(cx)
            .child(ui::card_title("Agent control", cx).mb(zpx(12.0)))
            .children(error.map(|e| div().mb(zpx(12.0)).child(ui::note(e, true, cx))))
            .child(ui::rows(
                [
                    ui::row(
                        "Access",
                        Some("Agents in bypass mode get Full unless this is Off."),
                        access.w(zpx(120.0)),
                        cx,
                    )
                    .into_any_element(),
                    number("Max depth", Limit::Depth),
                    number("Max live children", Limit::Live),
                    number("Max agent hops", Limit::Hops),
                ],
                cx,
            ))
    }

    fn render_lead(
        &self,
        lead: &LeadSettings,
        every_agent: u32,
        lead_error: Option<&UiError>,
        project: Option<&str>,
        codex: &CodexSettings,
        cx: &App,
    ) -> gpui::Div {
        let harness = project.map_or_else(
            || effective_harness(lead.harness),
            |path| lead.harness(path),
        );
        let project = project.map(str::to_string);
        let engine_title = project.as_ref().map_or_else(
            || "Default engine".into(),
            |path| format!("Engine for {}", basename(path)),
        );
        let nav = self.ctx.nav.clone();
        let engine_options: Vec<(&str, &str)> = LEAD_HARNESSES
            .iter()
            .map(|(h, label)| (h.as_str(), *label))
            .collect();
        let this = self.this.clone();
        let engine = ui::segmented(
            "settings:agent-control:lead:harness",
            &engine_options,
            harness.as_str(),
            pick(move |v, window, cx| {
                let Some(next) = parse_lead_harness(v).filter(|h| *h != harness) else {
                    return;
                };
                if let Some(path) = project.clone() {
                    let control = this.clone();
                    let _ = nav.update(cx, |nav, cx| {
                        nav.rpc(
                            move |client| async move {
                                if !client.server_features().lead_harness {
                                    return Err(
                                        hyprlayer_client::error::AppError::server_unavailable_with(
                                            "This Hyprlayer server can't change the Lead's engine.",
                                            "Update it from the Hyprlayer server panel.",
                                        )
                                        .into(),
                                    );
                                }
                                // server-compat: gated on lead_harness
                                client.set_lead_harness(path, Some(next)).await
                            },
                            move |_, result, _, cx| {
                                let _ = control.update(cx, |this, cx| {
                                    this.engine_error = result.err();
                                    cx.notify();
                                });
                            },
                            window,
                            cx,
                        );
                    });
                } else {
                    let _ = this.update(cx, |this, cx| {
                        this.lead(move |l| l.harness = Some(next), cx)
                    });
                }
            }),
            cx,
        );
        let settings = self.ctx.settings.clone();
        let error_banner = lead_error.map(|err| {
            let settings = settings.clone();
            div().mb(zpx(12.0)).child(ui::error_note(
                "settings:agent-control:lead:error",
                err,
                Some(click({
                    let this = self.this.clone();
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.engine_error = None;
                            cx.notify();
                        });
                        settings.update(cx, |s, cx| s.clear_error(cx));
                    }
                })),
                cx,
            ))
        });

        let configured = lead.model_settings(harness);
        let value = configured.model.clone().unwrap_or_default();
        let (mut choices, tiers) = if harness == Harness::Codex {
            let models = self
                .codex
                .as_ref()
                .and_then(|q| q.read(cx).last())
                .map_or(&[][..], |p| p.models.as_slice());
            let selected = configured.model.clone().or_else(|| codex.preferred_model());
            let supported = models
                .iter()
                .find(|m| Some(&m.id) == selected.as_ref())
                .map_or(&[][..], |m| m.supported_efforts.as_slice());
            let choices = codex_choices(codex, models)
                .into_iter()
                .map(|(value, label)| Choice::new(value, label))
                .collect::<Vec<_>>();
            (choices, catalog::codex_efforts(supported))
        } else {
            let probe = self.probe.read(cx).last();
            let catalog = catalog::claude_models(probe.map(|p| p.models.as_slice()));
            let choices = catalog
                .iter()
                .filter(|m| !m.disabled)
                .map(|m| Choice::new(m.flag.clone().unwrap_or_default(), m.display()))
                .collect();
            let tiers = catalog
                .iter()
                .find(|m| m.flag.as_deref().unwrap_or("") == value)
                .map(catalog::efforts_for)
                .unwrap_or_default();
            (choices, tiers)
        };
        if !choices.iter().any(|c| c.value == value) {
            choices.push(Choice::new(value.clone(), value.clone()));
        }

        let (this, current) = (self.this.clone(), value.clone());
        let model = ui::select(
            "settings:agent-control:lead:model",
            &value,
            choices,
            false,
            &self.ctx.menus,
            pick(move |v, _, cx| {
                if v == current {
                    return;
                }
                let model = (!v.is_empty()).then(|| v.to_string());
                let _ = this.update(cx, |this, cx| {
                    this.lead(
                        move |l| {
                            let chosen = LeadModelSettings {
                                model: model.clone(),
                                effort: None,
                            };
                            l.set_model_settings(harness, chosen)
                        },
                        cx,
                    )
                });
            }),
            cx,
        );
        let effort = (!tiers.is_empty()).then(|| {
            let current = configured.effort.clone().unwrap_or_default();
            let choices = std::iter::once(Choice::new("", "Default"))
                .chain(
                    tiers
                        .iter()
                        .map(|tier| Choice::new(tier.key.clone(), tier.label.clone())),
                )
                .collect();
            let (this, shown) = (self.this.clone(), current.clone());
            ui::select(
                "settings:agent-control:lead:effort",
                &shown,
                choices,
                false,
                &self.ctx.menus,
                pick(move |v, _, cx| {
                    if v == current {
                        return;
                    }
                    let effort = (!v.is_empty()).then(|| v.to_string());
                    let _ = this.update(cx, |this, cx| {
                        this.lead(
                            move |l| {
                                let chosen = LeadModelSettings {
                                    effort: effort.clone(),
                                    ..l.model_settings(harness)
                                };
                                l.set_model_settings(harness, chosen)
                            },
                            cx,
                        )
                    });
                }),
                cx,
            )
        });

        // A server before 0.9.4 has no per-engine choice: it drops a codex pick and never applies one.
        let unsavable = harness == Harness::Codex
            && self
                .ctx
                .connection
                .read(cx)
                .client()
                .is_some_and(|client| !client.server_features().lead_chat_handoff);
        let (model_note, model_controls) = if unsavable {
            (
                "This Hyprlayer server can't save a codex Lead's model. Update it from the Hyprlayer server panel.",
                div(),
            )
        } else {
            (
                "The Lead plans and judges; its agents use their own stage's model.",
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(model.w(zpx(160.0)))
                    .children(effort.map(|e| e.w(zpx(120.0)))),
            )
        };

        let mode = lead.permission_mode();
        let this = self.this.clone();
        let permission = ui::select(
            "settings:agent-control:lead:permission-mode",
            mode.as_str(),
            MODES
                .iter()
                .map(|(m, label)| Choice::new(m.as_str(), *label))
                .collect(),
            false,
            &self.ctx.menus,
            pick(move |v, _, cx| {
                let Some(next) = PermissionMode::try_parse(v).filter(|m| *m != mode) else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    this.lead(
                        move |l| l.permission_mode = LeadPermissionMode(Some(next)),
                        cx,
                    )
                });
            }),
            cx,
        );

        let lead_limit = format!(
            "The Lead's own limit, above every agent's {every_agent}: a validator runs while the builder keeps going."
        );
        let (this, on) = (self.this.clone(), lead.enabled);
        ui::card(cx)
            .child(ui::card_head(
                "Lead Engineer",
                Some("One per project, on its main checkout. It starts, checks and lands work in the project's workstreams, inside the guardrails below."),
                cx,
            ))
            .children(error_banner)
            .child(ui::rows(
                [
                    ui::row(
                        "Start a Lead on every project",
                        Some("Off leaves main as a plain workstream."),
                        ui::switch(
                            "settings:agent-control:lead:enabled",
                            on,
                            false,
                            click(move |_, cx| {
                                let _ = this
                                    .update(cx, |this, cx| this.lead(move |l| l.enabled = !on, cx));
                            }),
                            cx,
                        ),
                        cx,
                    )
                    .into_any_element(),
                    ui::row(
                        engine_title,
                        Some(SWITCH_NOTE),
                        engine,
                        cx,
                    )
                    .into_any_element(),
                    ui::row("Model", Some(model_note), model_controls, cx)
                    .into_any_element(),
                    ui::row(
                        "Permission mode",
                        Some("The Lead starts and resumes in this mode. If you change the mode on a running Lead, that Lead keeps your choice. Agents the Lead starts use the same mode unless the Lead asks for another."),
                        permission.w(zpx(180.0)),
                        cx,
                    )
                    .into_any_element(),
                    ui::row(
                        "Max live children",
                        Some(lead_limit.as_str()),
                        ui::number(
                            "settings:agent-control:lead:max-live-children",
                            self.field(Limit::LeadLive),
                            RANGE,
                            false,
                            cx,
                        ),
                        cx,
                    )
                    .into_any_element(),
                ],
                cx,
            ))
    }

    fn render_rule(&self, rule: &GuardrailRule, cx: &App) -> gpui::Div {
        let (flip, drop) = (self.this.clone(), self.this.clone());
        let (on, flip_id, drop_id) = (rule.enabled, rule.id.clone(), rule.id.clone());
        ui::row(
            rule.title.clone(),
            Some(rule.text.as_str()),
            div()
                .flex()
                .items_center()
                .gap(zpx(4.0))
                .child(ui::switch(
                    format!("settings:agent-control:rules:{}:enabled", rule.id),
                    on,
                    false,
                    click(move |_, cx| {
                        let id = flip_id.clone();
                        let _ = flip.update(cx, |this, cx| {
                            this.lead(
                                move |l| {
                                    if let Some(r) = l.rules.iter_mut().find(|r| r.id == id) {
                                        r.enabled = !on;
                                    }
                                },
                                cx,
                            )
                        });
                    }),
                    cx,
                ))
                .child(
                    ui::icon_button(
                        format!("settings:agent-control:rules:{}:remove", rule.id),
                        Key::Trash,
                        false,
                        click(move |_, cx| {
                            let id = drop_id.clone();
                            let _ = drop.update(cx, |this, cx| {
                                this.lead(move |l| l.rules.retain(|r| r.id != id), cx)
                            });
                        }),
                        cx,
                    )
                    .size(zpx(32.0)),
                ),
            cx,
        )
    }

    fn render_draft(&self, draft: &RuleDraft, window: &Window, cx: &App) -> gpui::Div {
        let (title, text) = draft.values(cx);
        let ready = !title.is_empty() && !text.is_empty() && self.adding.is_none();
        let (cancel, add) = (self.this.clone(), self.this.clone());
        div()
            .flex()
            .flex_col()
            .gap(zpx(8.0))
            .py(zpx(14.0))
            .child(tracked(
                "settings:agent-control:rules:draft:title",
                div().relative().child(ui::input(&draft.title, window, cx)),
            ))
            .child(tracked(
                "settings:agent-control:rules:draft:text",
                div().relative().child(ui::input(&draft.text, window, cx)),
            ))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(zpx(8.0))
                    .child(ui::small(ui::button(
                        "settings:agent-control:rules:draft:cancel",
                        "Cancel",
                        self.adding.is_some(),
                        click(move |_, cx| {
                            let _ = cancel.update(cx, |this, cx| {
                                this.draft = None;
                                cx.notify();
                            });
                        }),
                        cx,
                    )))
                    .child(tracked(
                        "settings:agent-control:rules:draft:add",
                        button(
                            "settings:agent-control:rules:draft:add",
                            "Add",
                            Variant::Primary,
                            cx,
                        )
                        .h(zpx(24.0))
                        .px(zpx(8.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .when(!ready, |b| b.opacity(0.5).cursor_default())
                        .when(ready, |b| {
                            b.on_click(move |_, _, cx| {
                                let _ = add.update(cx, |this, cx| this.add_rule(cx));
                            })
                        }),
                    )),
            )
    }

    fn render_project(
        &self,
        view: &LeadView,
        projects: &BTreeMap<String, LeadRuleScope>,
        cx: &App,
    ) -> gpui::Div {
        let t = tokens(cx);
        let path = view.project_path.clone();
        let scope = projects.get(&path).copied().unwrap_or_default();
        let this = self.this.clone();
        let target = path.clone();
        let select = ui::select(
            format!("settings:agent-control:project:{path}"),
            scope_id(scope),
            SCOPES
                .iter()
                .map(|(_, id, label)| Choice::new(*id, *label))
                .collect(),
            false,
            &self.ctx.menus,
            pick(move |v, _, cx| {
                let Some(next) = SCOPES
                    .iter()
                    .find(|s| s.1 == v && s.0 != scope)
                    .map(|s| s.0)
                else {
                    return;
                };
                let path = target.clone();
                let _ = this.update(cx, |this, cx| {
                    this.lead(move |l| _ = l.projects.insert(path.clone(), next), cx)
                });
            }),
            cx,
        );
        let rules = view.project_rules.as_ref().map(|file| {
            let (file, root) = (slashes(file), slashes(&path));
            let shown = file
                .strip_prefix(&format!("{}/", root.trim_end_matches('/')))
                .map_or(file.clone(), str::to_string);
            div()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .min_w_0()
                .child(ui::badge("Project rules active", ui::Tone::Warn, cx))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(shown),
                )
        });
        let detail = div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(ui::copy(
                if scope == LeadRuleScope::InheritOnly {
                    "Follows these rules and ignores its own file."
                } else {
                    "Follows these rules plus its own file, if it has one."
                },
                cx,
            ))
            .children(rules);
        ui::row_with(
            basename(&path),
            Some(detail.into_any_element()),
            select.w(zpx(140.0)),
            cx,
        )
    }

    fn leads(&self, cx: &App) -> Vec<LeadView> {
        self.ctx
            .nav
            .upgrade()
            .and_then(|nav| nav.read(cx).leads.read(cx).last().cloned())
            .unwrap_or_default()
    }
}

impl Render for AgentControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return div();
        };
        let limits_error = (!self.error_in_lead)
            .then(|| store.error.as_ref().map(|e| e.message.clone()))
            .flatten();
        let lead_error = self
            .engine_error
            .clone()
            .or_else(|| self.error_in_lead.then(|| store.error.clone()).flatten());
        let project = self
            .ctx
            .nav
            .upgrade()
            .and_then(|nav| nav.read(cx).settings_project().map(str::to_string));
        let leads = self.leads(cx);
        let project = project
            .as_deref()
            .filter(|path| leads.iter().any(|l| l.project_path == *path));
        if self.codex.is_none()
            && a.agent_control.lead.as_ref().is_some_and(|lead| {
                project.map_or_else(
                    || effective_harness(lead.harness),
                    |path| lead.harness(path),
                ) == Harness::Codex
            })
        {
            self.codex = Some(catalog::codex_probe(&self.ctx.connection, &self.ctx.io, cx));
        }
        let lead = a.agent_control.lead.as_ref().map(|lead| {
            let this = self.this.clone();
            let header = div()
                .flex()
                .items_start()
                .justify_between()
                .gap(zpx(16.0))
                .child(div().flex_1().min_w_0().child(ui::card_head(
                    "Guardrails",
                    Some("Rules the Lead follows and writes into every brief it gives an agent. A project can add its own in .claude/agents/lead-engineer.md."),
                    cx,
                )))
                .child(ui::small(ui::button(
                    "settings:agent-control:rules:add",
                    "Add rule",
                    self.draft.is_some(),
                    click(move |window, cx| {
                        let _ = this.update(cx, |this, cx| this.open_draft(window, cx));
                    }),
                    cx,
                )));
            let rows = lead
                .rules
                .iter()
                .map(|r| self.render_rule(r, cx).into_any_element())
                .chain(
                    self.draft
                        .as_ref()
                        .map(|d| self.render_draft(d, window, cx).into_any_element()),
                )
                .chain(leads.iter().map(|l| {
                    self.render_project(l, &lead.projects, cx)
                        .into_any_element()
                }))
                .collect::<Vec<_>>();
            (
                self.render_lead(lead, a.agent_control.max_live_children, lead_error.as_ref(), project, &a.providers.codex, cx),
                ui::card(cx).child(header).child(ui::rows(rows, cx)),
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(14.0))
            .child(self.render_limits(&a, limits_error, cx))
            .when_some(lead, |page, (lead, guardrails)| {
                page.child(lead).child(guardrails)
            })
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
        let lead = c.lead.as_ref().map(|l| {
            json!({
                "enabled": l.enabled,
                "harness": effective_harness(l.harness).as_str(),
                "model": l.model,
                "effort": l.effort,
                "permissionMode": l.permission_mode().as_str(),
                "maxLiveChildren": l.max_live_children,
                "rules": l.rules.iter().map(|r| json!({
                    "id": r.id,
                    "title": r.title,
                    "enabled": r.enabled,
                })).collect::<Vec<_>>(),
                "projects": l.projects.iter().map(|(p, s)| (p.clone(), json!(scope_id(*s)))).collect::<serde_json::Map<_, _>>(),
            })
        });
        json!({
            "level": c.level.as_str(),
            "maxDepth": c.max_depth,
            "maxLiveChildren": c.max_live_children,
            "maxAgentHops": c.max_agent_hops,
            "fields": fields,
            "lead": lead,
            "leads": self.leads(cx).iter().map(|l| json!({
                "path": l.project_path,
                "rulesFile": l.project_rules,
            })).collect::<Vec<_>>(),
            "modelsLoaded": self.probe.read(cx).last().is_some(),
            "draft": self.draft.as_ref().map(|d| {
                let (title, text) = d.values(cx);
                json!({ "title": title, "text": text })
            }),
            "adding": self.adding,
            "saving": store.pending() > 0,
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_codex_lead_lists_codex_models_and_defaults_to_one() {
        let catalog = ["gpt-6.1", "gpt-6.2-sol"].map(|id| CodexModel {
            id: id.into(),
            display_name: id.into(),
            supported_efforts: Vec::new(),
        });
        let choices = |codex: &CodexSettings| codex_choices(codex, &catalog);
        let of = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(v, l)| (v.to_string(), l.to_string()))
                .collect()
        };

        assert_eq!(
            choices(&CodexSettings {
                selected_models: vec!["gpt-6.2-sol".into()],
                ..CodexSettings::default()
            }),
            of(&[
                ("", "Default (gpt-6.2-sol)"),
                ("gpt-6.2-sol", "gpt-6.2-sol")
            ])
        );
        assert_eq!(
            choices(&CodexSettings::default()),
            of(&[
                ("", "Default"),
                ("gpt-6.1", "gpt-6.1"),
                ("gpt-6.2-sol", "gpt-6.2-sol")
            ])
        );
    }
}
