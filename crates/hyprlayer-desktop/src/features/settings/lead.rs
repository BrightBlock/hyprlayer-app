//! Lead Engineer (`LeadSettings.tsx`): the defaults every project's Lead starts from, and the
//! guardrails it follows. Per-project choices live with the project. Never writes
//! `lead.remote_control`.

use gpui::Focusable as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_core::antigravity::{AntigravityModel, AntigravityProbe};
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::codex::{CodexModel, CodexProbe};
use hyprlayer_core::settings::{
    AntigravitySettings, CodexSettings, GuardrailRule, LeadModelSettings, LeadPermissionMode,
    LeadSettings, ProviderSettings,
};
use hyprlayer_models::{Harness, PermissionMode};
use hyprlayer_ui::button::{Variant, button};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::Ground;
use hyprlayer_ui::track::tracked;
use serde_json::{Value, json};

use super::ui::{self, Choice, Committed, Field, Spin, click, pick};
use super::{Ctx, Tab};
use crate::catalog;
use crate::features::lead::harness::{
    SWITCH_NOTE, effective_harness, lead_options, parse_lead_harness,
};
use crate::navigation::toast::{Toast, Tone};
use crate::query::Query;

const MODES: [(PermissionMode, &str); 6] = [
    (PermissionMode::Default, "Ask each time"),
    (PermissionMode::AcceptEdits, "Accept edits"),
    (PermissionMode::Plan, "Plan only"),
    (PermissionMode::Auto, "Auto"),
    (PermissionMode::DontAsk, "Don't ask"),
    (PermissionMode::BypassPermissions, "Bypass permissions"),
];

/// Max live agents is a whole number from 1 to 50.
const RANGE: Spin = Spin {
    min: 1.0,
    max: 50.0,
    step: 1.0,
    whole: true,
};

/// The dump's key for Max live agents, as Agent access names its own limits.
const LIVE: &str = "lead:max-live-children";

struct RuleDraft {
    title: Entity<InputState>,
    text: Entity<InputState>,
    /// Set when the draft opens; its first paint scrolls it into view, then clears it.
    reveal: std::rc::Rc<std::cell::Cell<bool>>,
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

pub struct Lead {
    ctx: Ctx,
    this: WeakEntity<Self>,
    probe: Entity<Query<(), ClaudeProbe>>,
    codex: Option<Entity<Query<(), CodexProbe>>>,
    antigravity: Option<Entity<Query<(), AntigravityProbe>>>,
    live: Entity<Field>,
    draft: Option<RuleDraft>,
    /// The new rule's id while its save is in flight; the draft clears once it lands.
    adding: Option<String>,
    _subscriptions: Vec<Subscription>,
}

fn limit(text: &str) -> Option<u32> {
    text.trim()
        .parse()
        .ok()
        .filter(|n: &u32| RANGE.holds(f64::from(*n)))
}

fn stored_live(lead: Option<&LeadSettings>) -> Option<u32> {
    lead.map(|l| l.max_live_children)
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

fn antigravity_choices(
    antigravity: &AntigravitySettings,
    models: &[AntigravityModel],
) -> Vec<(String, String)> {
    let display = |id: &str| {
        models
            .iter()
            .find(|m| m.id == id)
            .map_or_else(|| id.to_string(), |m| m.display_name.clone())
    };
    let default = antigravity.preferred_model().map_or_else(
        || "Default".to_string(),
        |id| format!("Default ({})", display(&id)),
    );
    let ids: Vec<&String> = match antigravity.selected_models.is_empty() {
        true => models.iter().map(|m| &m.id).collect(),
        false => antigravity.selected_models.iter().collect(),
    };
    std::iter::once((String::new(), default))
        .chain(ids.into_iter().map(|id| (id.clone(), display(id))))
        .collect()
}

impl Lead {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = ctx
            .settings
            .read(cx)
            .view()
            .and_then(|a| stored_live(a.agent_control.lead.as_ref()))
            .map(|n| n.to_string())
            .unwrap_or_default();
        let live = cx.new(|cx| Field::new(&saved, "", false, window, cx));
        let follow = cx.observe_in(&ctx.settings, window, |this, _, window, cx| {
            this.follow(window, cx);
            cx.notify();
        });
        let commit = cx.subscribe_in(&live, window, |this, _, Committed(text), window, cx| {
            this.commit_live(text, window, cx)
        });
        Self {
            ctx: ctx.clone(),
            this: cx.weak_entity(),
            probe: catalog::claude_probe(&ctx.connection, &ctx.io, cx),
            codex: None,
            antigravity: None,
            live,
            draft: None,
            adding: None,
            _subscriptions: vec![follow, commit],
        }
    }

    /// The field follows the stored limit (reverting a failed write); a landed rule clears its draft.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.ctx.settings.read(cx);
        let Some(view) = store.view() else {
            return;
        };
        let idle = store.pending() == 0;
        let lead = view.agent_control.lead.as_ref();
        if let Some(n) = stored_live(lead) {
            self.live
                .update(cx, |f, cx| f.sync(&n.to_string(), window, cx));
        }
        if let Some(id) = self.adding.as_ref().filter(|_| idle) {
            if lead.is_some_and(|l| l.rules.iter().any(|r| &r.id == id)) {
                self.draft = None;
            }
            self.adding = None;
        }
    }

    fn lead(&mut self, patch: impl Fn(&mut LeadSettings) + 'static, cx: &mut App) {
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

    fn commit_live(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .ctx
            .settings
            .read(cx)
            .view()
            .and_then(|a| stored_live(a.agent_control.lead.as_ref()));
        let field = self.live.clone();
        match limit(text) {
            Some(n) if Some(n) != current => {
                self.lead(move |l| l.max_live_children = n, cx);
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
            reveal: std::rc::Rc::new(std::cell::Cell::new(true)),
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

    /// Removes the rule, with an Undo that puts it back in its place.
    fn remove_rule(&mut self, id: &str, cx: &mut Context<Self>) {
        let found = self.ctx.settings.read(cx).view().and_then(|a| {
            let rules = &a.agent_control.lead.as_ref()?.rules;
            rules
                .iter()
                .position(|r| r.id == id)
                .map(|at| (at, rules[at].clone()))
        });
        let Some((at, rule)) = found else {
            return;
        };
        let gone = rule.id.clone();
        self.lead(move |l| l.rules.retain(|r| r.id != gone), cx);
        let (this, nav) = (self.this.clone(), self.ctx.nav.clone());
        let title = format!("Removed the rule “{}”", rule.title);
        let toast = Toast::new(title, Tone::Ok)
            .action("Undo", move |_, cx| {
                let rule = rule.clone();
                let _ = this.update(cx, |this, cx| {
                    this.lead(
                        move |l| {
                            if !l.rules.iter().any(|r| r.id == rule.id) {
                                l.rules.insert(at.min(l.rules.len()), rule.clone());
                            }
                        },
                        cx,
                    )
                });
                let _ = nav.update(cx, |n, cx| n.hide_toast(cx));
            })
            .timed();
        let _ = self.ctx.nav.update(cx, |n, cx| n.show_toast(toast, cx));
    }

    /// The model choices for `harness`, and the effort tiers of the model in `value`.
    fn models(
        &self,
        harness: Harness,
        configured: &LeadModelSettings,
        providers: &ProviderSettings,
        cx: &App,
    ) -> (Vec<Choice>, Vec<catalog::Tier>) {
        let value = configured.model.clone().unwrap_or_default();
        let (mut choices, tiers) = match harness {
            Harness::Claude => {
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
            }
            Harness::Codex => {
                let models = self
                    .codex
                    .as_ref()
                    .and_then(|q| q.read(cx).last())
                    .map_or(&[][..], |p| p.models.as_slice());
                let selected = configured
                    .model
                    .clone()
                    .or_else(|| providers.codex.preferred_model());
                let supported = models
                    .iter()
                    .find(|m| Some(&m.id) == selected.as_ref())
                    .map_or(&[][..], |m| m.supported_efforts.as_slice());
                let choices = codex_choices(&providers.codex, models)
                    .into_iter()
                    .map(|(value, label)| Choice::new(value, label))
                    .collect::<Vec<_>>();
                (choices, catalog::codex_efforts(supported))
            }
            Harness::Antigravity => {
                let models = self
                    .antigravity
                    .as_ref()
                    .and_then(|q| q.read(cx).last())
                    .map_or(&[][..], |p| p.models.as_slice());
                let selected = configured
                    .model
                    .clone()
                    .or_else(|| providers.antigravity.preferred_model());
                let supported = models
                    .iter()
                    .find(|m| Some(&m.id) == selected.as_ref())
                    .map_or(&[][..], |m| m.supported_efforts.as_slice());
                let choices = antigravity_choices(&providers.antigravity, models)
                    .into_iter()
                    .map(|(value, label)| Choice::new(value, label))
                    .collect::<Vec<_>>();
                (choices, catalog::antigravity_efforts(supported))
            }
            Harness::Opencode => (Vec::new(), Vec::new()),
        };
        if !choices.iter().any(|c| c.value == value) {
            let label = if harness == Harness::Antigravity {
                self.antigravity
                    .as_ref()
                    .and_then(|q| q.read(cx).last())
                    .and_then(|p| p.models.iter().find(|m| m.id == value))
                    .map_or_else(|| value.clone(), |m| m.display_name.clone())
            } else {
                value.clone()
            };
            choices.push(Choice::new(value, label));
        }
        (choices, tiers)
    }

    fn render_defaults(
        &self,
        lead: &LeadSettings,
        providers: &ProviderSettings,
        cx: &App,
    ) -> gpui::Div {
        let agy_lead = self.ctx.connection.read(cx).antigravity_lead_supported();
        let unsupported_saved = !agy_lead && lead.harness == Some(Harness::Antigravity);
        let harness = effective_harness(lead.harness, agy_lead);
        let harness_options = lead_options(agy_lead);
        let active_harness = if unsupported_saved {
            Harness::Antigravity.as_str()
        } else {
            harness.as_str()
        };
        let this = self.this.clone();
        let harness_picker = ui::segmented(
            "settings:agent-control:lead:harness",
            &harness_options,
            active_harness,
            pick(move |v, _, cx| {
                let Some(next) =
                    parse_lead_harness(v, agy_lead).filter(|h| unsupported_saved || *h != harness)
                else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    this.lead(move |l| l.harness = Some(next), cx)
                });
            }),
            Ground::Panel,
            cx,
        );

        let configured = lead.model_settings(harness);
        let value = configured.model.clone().unwrap_or_default();
        let (choices, tiers) = self.models(harness, &configured, providers, cx);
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
        let effort_value = configured.effort.clone().unwrap_or_default();
        let effort_choices = std::iter::once(Choice::new("", "Default"))
            .chain(
                tiers
                    .iter()
                    .map(|tier| Choice::new(tier.key.clone(), tier.label.clone())),
            )
            .collect();
        let (this, current) = (self.this.clone(), effort_value.clone());
        let effort = ui::select(
            "settings:agent-control:lead:effort",
            &effort_value,
            effort_choices,
            tiers.is_empty(),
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
        );

        // A server before 0.9.4 has no per-engine choice: it drops a codex pick and never applies one.
        let unsavable = harness == Harness::Codex
            && self
                .ctx
                .connection
                .read(cx)
                .client()
                .is_some_and(|client| !client.server_features().lead_chat_handoff);
        let model_rows = if unsupported_saved {
            vec![ui::row(
                "Model",
                Some("This Lead is set to Antigravity, which this Hyprlayer server doesn't support. Update it from the Hyprlayer server panel."),
                div(),
                cx,
            )
            .into_any_element()]
        } else if unsavable {
            vec![ui::row(
                "Model",
                Some("This Hyprlayer server can't save a codex Lead's model. Update it from the Hyprlayer server panel."),
                div(),
                cx,
            )
            .into_any_element()]
        } else {
            vec![
                ui::row("Model", None, model.w(zpx(200.0)), cx).into_any_element(),
                ui::row("Effort", None, effort.w(zpx(170.0)), cx).into_any_element(),
            ]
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

        let (this, on) = (self.this.clone(), lead.enabled);
        let rows = [
            ui::row(
                "Start a Lead on every project",
                Some("Off leaves main as a plain workstream."),
                ui::switch(
                    "settings:agent-control:lead:enabled",
                    on,
                    false,
                    click(move |_, cx| {
                        let _ = this.update(cx, |this, cx| this.lead(move |l| l.enabled = !on, cx));
                    }),
                    cx,
                ),
                cx,
            )
            .into_any_element(),
            ui::row("Harness", Some(SWITCH_NOTE), harness_picker, cx).into_any_element(),
        ]
        .into_iter()
        .chain(model_rows)
        .chain([
            ui::row(
                "Permission mode",
                Some("Agents it starts never get more than this."),
                permission.w(zpx(180.0)),
                cx,
            )
            .into_any_element(),
            ui::row(
                "Max live agents",
                Some("Agents the Lead can run at once."),
                ui::number(
                    "settings:agent-control:lead:max-live-children",
                    &self.live,
                    RANGE,
                    false,
                    cx,
                ),
                cx,
            )
            .into_any_element(),
        ]);
        ui::card(cx).child(ui::rows(rows, cx))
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
                            let _ = drop.update(cx, |this, cx| this.remove_rule(&id, cx));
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
        let (reveal, scroll) = (draft.reveal.clone(), self.ctx.scroll.clone());
        let into_view = gpui::canvas(
            move |bounds, window, _| {
                if !reveal.replace(false) {
                    return;
                }
                let view = scroll.bounds();
                let below =
                    bounds.bottom() - view.bottom() + zpx(24.0).to_pixels(window.rem_size());
                if below > gpui::px(0.0) {
                    let offset = scroll.offset();
                    let y = (offset.y - below).max(-scroll.max_offset().y);
                    scroll.set_offset(gpui::point(offset.x, y));
                    window.refresh();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        div()
            .relative()
            .flex()
            .flex_col()
            .gap(zpx(8.0))
            .py(zpx(14.0))
            .child(into_view)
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
                            Variant::Accent,
                            Ground::Panel,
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

    fn render_guardrails(&self, lead: &LeadSettings, window: &Window, cx: &App) -> gpui::Div {
        let this = self.this.clone();
        let header = div()
            .flex()
            .items_start()
            .justify_between()
            .gap(zpx(16.0))
            .child(div().flex_1().min_w_0().child(ui::card_head(
                "Guardrails",
                Some("Rules the Lead follows and passes to every agent."),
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
            );
        ui::card(cx).child(header).child(ui::rows(rows, cx))
    }
}

impl Render for Lead {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return div();
        };
        let error = store.error.clone();
        let Some(lead) = a.agent_control.lead.as_ref() else {
            return div();
        };
        let agy_lead = self.ctx.connection.read(cx).antigravity_lead_supported();
        let harness = effective_harness(lead.harness, agy_lead);
        if self.codex.is_none() && harness == Harness::Codex {
            let q = catalog::codex_probe(&self.ctx.connection, &self.ctx.io, cx);
            cx.observe(&q, |_, _, cx| cx.notify()).detach();
            self.codex = Some(q);
        }
        if self.antigravity.is_none()
            && harness == Harness::Antigravity
            && self.ctx.connection.read(cx).antigravity_supported()
        {
            let q = catalog::antigravity_probe(&self.ctx.connection, &self.ctx.io, cx);
            cx.observe(&q, |_, _, cx| cx.notify()).detach();
            self.antigravity = Some(q);
        }
        let settings = self.ctx.settings.clone();
        let error_banner = error.map(|err| {
            ui::error_note(
                "settings:agent-control:lead:error",
                &err,
                Some(click(move |_, cx| {
                    settings.update(cx, |s, cx| s.clear_error(cx))
                })),
                cx,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(14.0))
            .children(error_banner)
            .child(self.render_defaults(lead, &a.providers, cx))
            .child(self.render_guardrails(lead, window, cx))
    }
}

impl Tab for Lead {
    fn dump(&self, cx: &App) -> Value {
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return Value::Null;
        };
        let agy_lead = self.ctx.connection.read(cx).antigravity_lead_supported();
        let lead = a.agent_control.lead.as_ref().map(|l| {
            json!({
                "enabled": l.enabled,
                "harness": if !agy_lead && l.harness == Some(Harness::Antigravity) {
                    Harness::Antigravity.as_str()
                } else {
                    effective_harness(l.harness, agy_lead).as_str()
                },
                "model": l.model,
                "effort": l.effort,
                "engineModels": l.engine_models,
                "permissionMode": l.permission_mode().as_str(),
                "maxLiveChildren": l.max_live_children,
                "rules": l.rules.iter().map(|r| json!({
                    "id": r.id,
                    "title": r.title,
                    "enabled": r.enabled,
                })).collect::<Vec<_>>(),
            })
        });
        json!({
            "lead": lead,
            "fields": { LIVE: self.live.read(cx).dump(cx) },
            "modelsLoaded": self.probe.read(cx).last().is_some(),
            "antigravityLoaded": self.antigravity.as_ref().is_some_and(|q| q.read(cx).last().is_some()),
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
