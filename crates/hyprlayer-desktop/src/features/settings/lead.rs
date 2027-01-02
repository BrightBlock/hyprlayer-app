//! Lead Engineer (`LeadSettings.tsx`): the defaults every project's Lead starts from, and the
//! guardrails it follows. Per-project choices live with the project. Never writes
//! `lead.remote_control`.

use gpui::Focusable as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window, div,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_core::settings::{
    GuardrailRule, LeadModelSettings, LeadPermissionMode, LeadSettings, ProviderSettings,
};
use hyprlayer_models::PermissionMode;
use hyprlayer_proto::Features;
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
    LeadChoice, SWITCH_NOTE, lead_options, parse_lead_harness, resolve_lead_choice,
};
use crate::navigation::toast::{Toast, Tone};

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
    probes: catalog::LeadProbes,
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
            probes: catalog::LeadProbes::new(&ctx.connection, &ctx.io, cx),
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

    fn render_model_rows(
        &self,
        choice: LeadChoice,
        lead: &LeadSettings,
        providers: &ProviderSettings,
        server_features: Option<Features>,
        cx: &App,
    ) -> Vec<AnyElement> {
        if let Some(unsupported) = choice.unsupported {
            let note = format!(
                "This Lead is set to {}, which this Hyprlayer server doesn't support. Update it from the Hyprlayer server panel.",
                unsupported.display_name()
            );
            return vec![ui::row("Model", Some(note.as_str()), div(), cx).into_any_element()];
        }
        let harness = choice.shown;
        if server_features.is_some_and(|f| !f.saves_lead_defaults(harness.as_str())) {
            let note = format!(
                "This Hyprlayer server can't save a {} Lead's model. Update it from the Hyprlayer server panel.",
                harness.as_str()
            );
            return vec![ui::row("Model", Some(note.as_str()), div(), cx).into_any_element()];
        }
        let configured = lead.model_settings(harness);
        let value = configured.model.clone().unwrap_or_default();
        let (raw_choices, tiers) = self
            .probes
            .lead_choices(harness, &configured, providers, cx);
        let choices = raw_choices
            .into_iter()
            .map(|(v, label)| Choice::new(v, label))
            .collect();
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
        vec![
            ui::row("Model", None, model.w(zpx(200.0)), cx).into_any_element(),
            ui::row("Effort", None, effort.w(zpx(170.0)), cx).into_any_element(),
        ]
    }

    fn render_defaults(
        &self,
        lead: &LeadSettings,
        providers: &ProviderSettings,
        cx: &App,
    ) -> gpui::Div {
        let server_features = self.ctx.connection.read(cx).server_features();
        let features = server_features.unwrap_or_default();
        let choice = resolve_lead_choice(lead.harness, &features);
        let harness = choice.shown;
        let unsupported_saved = choice.unsupported.is_some();
        let harness_options = lead_options(&features);
        let active_harness = choice.unsupported.unwrap_or(choice.shown).as_str();
        let this = self.this.clone();
        let harness_picker = ui::segmented(
            "settings:agent-control:lead:harness",
            &harness_options,
            active_harness,
            pick(move |v, _, cx| {
                let Some(next) =
                    parse_lead_harness(v, &features).filter(|h| unsupported_saved || *h != harness)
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
        let model_rows = self.render_model_rows(choice, lead, providers, server_features, cx);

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
        let features = self
            .ctx
            .connection
            .read(cx)
            .server_features()
            .unwrap_or_default();
        let choice = resolve_lead_choice(lead.harness, &features);
        self.probes
            .ensure(choice.shown, &self.ctx.connection, &self.ctx.io, cx);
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
        let features = self
            .ctx
            .connection
            .read(cx)
            .server_features()
            .unwrap_or_default();
        let lead = a.agent_control.lead.as_ref().map(|l| {
            let choice = resolve_lead_choice(l.harness, &features);
            json!({
                "enabled": l.enabled,
                "harness": choice.unsupported.unwrap_or(choice.shown).as_str(),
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
        Value::Object(
            [
                ("lead".into(), json!(lead)),
                (
                    "fields".into(),
                    json!({ LIVE: self.live.read(cx).dump(cx) }),
                ),
                (
                    "modelsLoaded".into(),
                    json!(self.probes.static_models_loaded(cx)),
                ),
                (
                    "draft".into(),
                    json!(self.draft.as_ref().map(|d| {
                        let (title, text) = d.values(cx);
                        json!({ "title": title, "text": text })
                    })),
                ),
                ("adding".into(), json!(self.adding)),
                ("saving".into(), json!(store.pending() > 0)),
                (
                    "error".into(),
                    json!(store.error.as_ref().map(|e| &e.message)),
                ),
            ]
            .into_iter()
            .chain(
                self.probes
                    .dynamic_loaded(cx)
                    .into_iter()
                    .map(|(key, loaded)| (key, json!(loaded))),
            )
            .collect(),
        )
    }
}
