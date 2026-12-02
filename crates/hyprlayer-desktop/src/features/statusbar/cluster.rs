//! `SessionControlsCluster.tsx`: the focused chat tab's context meter, permission pill, and model
//! and effort pickers, each opening a `Popover` (ADR-0006) above it, aligned to its right edge.

use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, Anchor, AnyElement, App, Context, Div, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::popover::Popover;
use gpui_component::tooltip::Tooltip;
use gpui_component::WindowExt as _;
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::codex::CodexProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::{PermissionMode, Stage};
use hyprlayer_ui::brand::mark;
use hyprlayer_ui::button::Variant;
use hyprlayer_ui::dialog::{sized, Size as DialogSize};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::popover::{self, popover};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::controls::{
    self, permission_items, permission_short, Choice, Confirm, ContextUse, Facts, Group, Item, Op,
    Permission, Pick, Picks, Plan, Resolved, Sources,
};
use super::goal_chip::GoalChip;
use crate::catalog;
use crate::error::UiError;
use crate::features::goals::permission_label;
use crate::features::session::composer::LaunchFor;
use crate::features::session::tab::SessionTab;
use crate::features::settings::Section;
use crate::features::workstreams::footer;
use crate::navigation::Navigation;
use crate::query::Query;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    Context,
    Permission,
    Model,
    Effort,
}

/// The cluster's open menu, its open "More models" folds, and the catalogs it reads.
#[derive(Default)]
pub struct ControlsState {
    open: Option<Menu>,
    expanded: HashSet<&'static str>,
    claude: Option<Entity<Query<(), ClaudeProbe>>>,
    codex: Option<Entity<Query<(), CodexProbe>>>,
    opencode: Option<Entity<Query<(), OpencodeCatalog>>>,
}

impl ControlsState {
    pub fn close(&mut self) {
        self.open = None;
    }
}

fn divider(t: Tokens) -> Div {
    div().h(zpx(16.)).w(zpx(1.)).flex_none().bg(t.edge)
}

fn separator(t: Tokens) -> Div {
    div().my(zpx(4.)).h(zpx(1.)).bg(t.edge)
}

fn dot(color: gpui::Hsla) -> Div {
    div().size(zpx(6.)).flex_none().rounded_full().bg(color)
}

fn tip(text: String) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

/// A popover trigger's wrapper that lets a `min-w-0 shrink` button truncate, as in CSS.
pub(super) fn shrinking() -> gpui::StyleRefinement {
    gpui::StyleRefinement::default()
        .flex()
        .min_w_0()
        .flex_shrink_1()
}

/// `BAR_BUTTON`: 24px, 6px apart and padded, `hover` behind it, half opacity when disabled.
fn bar_button(id: &'static str, enabled: bool, hover: gpui::Hsla) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .h(zpx(24.))
        .flex_none()
        .flex()
        .items_center()
        .gap(zpx(6.))
        .px(zpx(6.))
        .rounded(zpx(3.))
        .when(enabled, |el| {
            el.cursor_pointer().hover(move |s| s.bg(hover))
        })
        .when(!enabled, |el| el.opacity(0.5).cursor_not_allowed())
}

/// `meterClasses`: a usage limit is not an error, so nothing is `bad`.
pub(super) fn meter_colors(percent: u32, t: Tokens) -> (gpui::Hsla, gpui::Hsla, FontWeight) {
    match percent {
        100.. => (t.ink, t.ink, FontWeight::SEMIBOLD),
        90.. => (t.warn, t.ink, FontWeight::SEMIBOLD),
        _ => (t.ink_dim, t.ink_dim, FontWeight::NORMAL),
    }
}

/// `MenuItem` inside `OptionMenuList`: the current option is ink with a check, not a highlight.
fn item_row(id: String, item: &Item, active: bool, grouped: bool, t: Tokens) -> Stateful<Div> {
    let enabled = item.disabled.is_none();
    let ink = match (enabled, item.danger, item.accent, active) {
        (false, ..) => t.ink_dim.opacity(0.4),
        (true, true, ..) => t.bad,
        (true, _, true, _) => t.accent,
        (true, _, _, true) => t.ink,
        _ => t.ink_dim,
    };
    let hover = if item.danger {
        t.bad.opacity(0.1)
    } else {
        t.panel_2
    };
    let hint = item.hint.clone().map(|h| {
        div()
            .flex_none()
            .when(!enabled && grouped, |el| {
                el.typed(Type::UiSm).text_color(t.ink_dim.opacity(0.7))
            })
            .when(enabled, |el| el.text_color(t.ink_dim))
            .child(h)
    });
    let label = div()
        .when(grouped, |el| el.flex_1().min_w_0().truncate())
        .child(item.label.clone());
    tracked(
        id.clone(),
        div()
            .id(SharedString::from(id))
            .relative()
            .w_full()
            .flex()
            .items_center()
            .gap(zpx(8.))
            .px(zpx(10.))
            .py(zpx(6.))
            .rounded(zpx(3.))
            .typed(Type::Body)
            .text_color(ink)
            .when(enabled, |el| {
                el.cursor_pointer().hover(move |s| s.bg(hover))
            })
            .when(!enabled, |el| el.opacity(0.5).cursor_not_allowed())
            .when_some(item.disabled.clone(), |el, why| el.tooltip(tip(why)))
            .children(
                item.brand
                    .map(|b| div().flex_none().child(mark(b, Size::Sm))),
            )
            .child(label)
            .children(hint)
            .when(enabled && active, |el| {
                el.child(div().ml_auto().child(icon(Key::Check, Size::Sm)))
            }),
    )
}

/// The stage an unstarted tab launches in.
fn stage_of(tab: &Entity<SessionTab>, cx: &App) -> Stage {
    (tab.read(cx).composer(cx)).map_or(Stage::General, |c| c.read(cx).stage())
}

fn heading(group: &Group, t: Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .gap(zpx(8.))
        .px(zpx(10.))
        .py(zpx(4.))
        .typed(Type::UiSm)
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.ink_dim.opacity(0.7))
        .child(div().flex_none().child(mark(group.brand, Size::Sm)))
        .child(group.label)
}

impl Navigation {
    /// None while the review replaces the panes, as Tauri's cluster unmounts with them.
    fn focused_session(&self) -> Option<Entity<SessionTab>> {
        (!crate::features::review::shown(self))
            .then(|| self.active_view())
            .flatten()
            .and_then(|view| SessionTab::of(&view))
    }

    /// Read once a chat tab is focused, as Tauri's chat pane reads them when it mounts.
    fn want_catalogs(&mut self, cx: &mut Context<Self>) {
        if self.controls.claude.is_none() {
            self.controls.claude = Some(catalog::claude_probe(&self.connection, &self.io, cx));
        }
        if self.controls.codex.is_none() {
            self.controls.codex = Some(catalog::codex_probe(&self.connection, &self.io, cx));
        }
        let opencode = (self.settings.read(cx).last())
            .is_some_and(|s| !s.providers.opencode.selected_models.is_empty());
        if opencode && self.controls.opencode.is_none() {
            self.controls.opencode =
                Some(catalog::opencode_catalog(&self.connection, &self.io, cx));
        }
    }

    fn with_facts<R>(
        &self,
        tab: &Entity<SessionTab>,
        stage: Stage,
        cx: &App,
        f: impl FnOnce(&Picks, Facts, Sources) -> R,
    ) -> R {
        let t = tab.read(cx);
        let id = t.session_id();
        let row = id.and_then(|id| {
            let rows = self.sessions.read(cx).last()?;
            rows.iter().find(|a| a.session.id == id).map(|a| &a.session)
        });
        let probe = (self.controls.claude.as_ref()).and_then(|q| q.read(cx).last());
        let claude = catalog::claude_models(probe.map(|p| p.models.as_slice()));
        let codex = (self.controls.codex.as_ref())
            .and_then(|q| q.read(cx).last())
            .map_or(&[][..], |p| p.models.as_slice());
        let opencode = (self.controls.opencode.as_ref())
            .and_then(|q| q.read(cx).last())
            .map_or(&[][..], |c| c.providers.as_slice());
        let facts = Facts {
            started: id.is_some(),
            row,
            entry: t.model().and_then(|m| m.read(cx).entry()),
            stage,
        };
        let sources = Sources {
            settings: self.settings.read(cx).last(),
            claude: &claude,
            codex,
            opencode,
        };
        f(&t.picks, facts, sources)
    }

    fn resolve_for(&self, tab: &Entity<SessionTab>, cx: &App) -> Resolved {
        self.with_facts(tab, stage_of(tab, cx), cx, controls::resolve)
    }

    /// The goal chip, while the focused session has a goal.
    fn goal_chip(&self, tab: &Entity<SessionTab>, cx: &App) -> Option<Entity<GoalChip>> {
        let session = tab.read(cx).session_id()?;
        let chip = &self.goal.as_ref()?.chip;
        (chip.read(cx).shows(cx) && chip.read(cx).session(cx) == session).then(|| chip.clone())
    }

    pub fn controls_dump(&self, cx: &App) -> Value {
        let Some(tab) = self.focused_session() else {
            return Value::Null;
        };
        let mut dump = self.resolve_for(&tab, cx).controls.dump();
        dump["open"] = json!(self.controls.open.map(|m| format!("{m:?}").to_lowercase()));
        dump["goal"] = self
            .goal_chip(&tab, cx)
            .map_or(Value::Null, |c| c.read(cx).dump(cx));
        dump
    }

    pub fn render_session_controls(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tab = self.focused_session()?;
        self.want_catalogs(cx);
        let c = self.resolve_for(&tab, cx).controls;
        // `useMenuOpen`: a menu whose button is disabled closes for good.
        if !c.interactive && self.controls.open.is_some_and(|m| m != Menu::Context) {
            self.controls.open = None;
        }
        let t = tokens(cx);
        let context = c.context.map(|u| self.context_meter(u, cx));
        let permission = c
            .permission
            .map(|p| self.permission_pill(p, c.interactive, &tab, cx));
        let model = self.model_picker(&c.model, &c.groups, c.interactive, &tab, cx);
        let effort = (c.effort.as_ref())
            .map(|(choice, items)| self.effort_picker(choice, items, c.interactive, &tab, cx));
        let goal = self.goal_chip(&tab, cx);
        Some(
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(zpx(12.))
                .when_some(context, |el, meter| el.child(meter).child(divider(t)))
                .children(permission)
                // Model and effort read as one setting, so they sit closer than the cluster's gap.
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .child(model)
                        .children(effort),
                )
                .when_some(goal, |el, chip| el.child(divider(t)).child(chip))
                .into_any_element(),
        )
    }

    fn menu(
        &self,
        menu: Menu,
        id: &'static str,
        trigger: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Popover {
        let nav = cx.weak_entity();
        popover(SharedString::from(format!("{id}:popover")))
            .anchor(Anchor::BottomRight)
            .open(self.controls.open == Some(menu))
            .on_open_change(move |open, _, cx| {
                let _ = nav.update(cx, |this, cx| {
                    this.controls.open = open.then_some(menu);
                    cx.notify();
                });
            })
            .p(zpx(4.))
            .rounded(zpx(5.))
            .trigger(popover::trigger(trigger))
    }

    fn context_meter(&self, usage: ContextUse, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let percent = usage.percent();
        let (fill, ink, weight) = meter_colors(percent, t);
        let tokens_label = format!(
            "{} / {}",
            crate::features::session::rows::format_tokens(usage.tokens),
            crate::features::session::rows::format_tokens(usage.window)
        );
        let trigger = tracked(
            "status:ctx",
            bar_button("status:ctx", true, t.panel_2)
                .px(zpx(4.))
                .when(self.controls.open != Some(Menu::Context), |el| {
                    el.tooltip(tip(format!("Context {tokens_label}")))
                })
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(zpx(6.))
                        .child(div().typed(Type::UiSm).text_color(t.ink_4).child("ctx"))
                        .child(
                            div()
                                .h(zpx(4.))
                                .w(zpx(34.))
                                .rounded_full()
                                .overflow_hidden()
                                .bg(t.edge)
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(percent as f32 / 100.))
                                        .rounded_full()
                                        .bg(fill),
                                ),
                        )
                        .child(
                            div()
                                .typed(Type::UiSm)
                                .font_weight(weight)
                                .text_color(ink)
                                .child(format!("{percent}%")),
                        ),
                ),
        );
        let used = usage.used();
        let line = move |label: &'static str, value: String| {
            div()
                .flex()
                .justify_between()
                .child(div().text_color(t.ink_dim).child(label))
                .child(div().text_color(t.ink).child(value))
        };
        self.menu(Menu::Context, "status:ctx", trigger, cx)
            .w(zpx(256.))
            .p(zpx(12.))
            .content(move |_, _, _| {
                tracked(
                    "status:ctx:popover",
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .justify_between()
                                .child(
                                    div()
                                        .typed(Type::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.ink)
                                        .child("Context"),
                                )
                                .child(
                                    div()
                                        .typed(Type::Meta)
                                        .text_color(t.ink_dim)
                                        .child(tokens_label.clone()),
                                ),
                        )
                        .child(
                            div()
                                .mt(zpx(8.))
                                .h(zpx(6.))
                                .rounded_full()
                                .overflow_hidden()
                                .bg(t.edge)
                                .child(div().h_full().w(relative(used)).rounded_full().bg(fill)),
                        )
                        .child(
                            div()
                                .mt(zpx(10.))
                                .flex()
                                .flex_col()
                                .gap(zpx(4.))
                                .typed(Type::Ui)
                                .child(line("Used", format!("{:.1}%", used * 100.)))
                                .child(line("Free space", format!("{:.1}%", (1. - used) * 100.))),
                        ),
                )
            })
            .into_any_element()
    }

    fn permission_pill(
        &self,
        permission: Permission,
        interactive: bool,
        tab: &Entity<SessionTab>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let mode = if permission.planning {
            PermissionMode::Plan
        } else {
            permission.mode
        };
        let enabled = interactive && !permission.planning;
        let name = format!("Permission mode: {}", permission_label(mode));
        let title = if permission.planning {
            format!("{name}, until the agent finishes planning")
        } else {
            name
        };
        let danger = mode == PermissionMode::BypassPermissions;
        let trigger = tracked(
            "status:permission",
            bar_button("status:permission", enabled, t.edge)
                .px(zpx(8.))
                .bg(t.accent_soft)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink)
                .when(self.controls.open != Some(Menu::Permission), |el| {
                    el.tooltip(tip(title))
                })
                .child(dot(if danger { t.bad } else { t.ink }))
                .child(permission_short(mode)),
        );
        if !enabled {
            return trigger.into_any_element();
        }
        let (nav, tab) = (cx.weak_entity(), tab.clone());
        self.menu(Menu::Permission, "status:permission", trigger, cx)
            .min_w(zpx(176.))
            .content(move |_, _, cx| {
                let rows = permission_items().into_iter().map(|(m, item)| {
                    let (nav, tab) = (nav.clone(), tab.clone());
                    let id = format!("status:permission:{}", m.as_str());
                    item_row(id, &item, m == mode, false, tokens(cx)).on_click(
                        move |_, window, cx| {
                            let _ = nav.update(cx, |this, cx| {
                                this.pick(&tab, Pick::Permission(m), window, cx)
                            });
                        },
                    )
                });
                tracked(
                    "status:permission:menu",
                    div().relative().flex().flex_col().children(rows),
                )
            })
            .into_any_element()
    }

    fn model_picker(
        &self,
        model: &Choice,
        groups: &[Group],
        interactive: bool,
        tab: &Entity<SessionTab>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let trigger = tracked(
            "status:model",
            bar_button("status:model", interactive, t.panel_2)
                .min_w_0()
                .flex_shrink_1()
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink)
                .when(self.controls.open != Some(Menu::Model), |el| {
                    el.tooltip(tip(format!("Model: {}", model.label)))
                })
                .child(div().min_w_0().truncate().child(model.label.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink_4)
                        .child(icon(Key::ChevronDown, Size::Xs)),
                ),
        );
        if !interactive {
            return trigger.into_any_element();
        }
        let (nav, tab) = (cx.weak_entity(), tab.clone());
        let (groups, active) = (groups.to_vec(), model.active.clone());
        let expanded = self.controls.expanded.clone();
        self.menu(Menu::Model, "status:model", trigger, cx)
            .trigger_style(shrinking())
            .min_w(zpx(176.))
            .max_w(zpx(352.))
            .content(move |_, window, cx| {
                let t = tokens(cx);
                let row = |item: &Item| {
                    let (nav, tab, key) = (nav.clone(), tab.clone(), item.key.clone());
                    let id = format!("status:model:{}", item.key);
                    item_row(id, item, item.key == active, true, t).when(
                        item.disabled.is_none(),
                        |el| {
                            el.on_click(move |_, window, cx| {
                                let _ = nav.update(cx, |this, cx| {
                                    this.pick(&tab, Pick::Model(key.clone()), window, cx)
                                });
                            })
                        },
                    )
                };
                let sections = groups.iter().enumerate().map(|(i, g)| {
                    let open = expanded.contains(g.key) || g.more.iter().any(|m| m.key == active);
                    let more = (!g.more.is_empty()).then(|| {
                        let (nav, key) = (nav.clone(), g.key);
                        let id = format!("status:model:more:{key}");
                        tracked(
                            id.clone(),
                            div()
                                .id(SharedString::from(id))
                                .relative()
                                .flex()
                                .items_center()
                                .gap(zpx(8.))
                                .px(zpx(10.))
                                .py(zpx(6.))
                                .rounded(zpx(3.))
                                .typed(Type::Body)
                                .text_color(t.ink_dim)
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.panel_2))
                                .on_click(move |_, _, cx| {
                                    let _ = nav.update(cx, |this, cx| {
                                        if !this.controls.expanded.remove(key) {
                                            this.controls.expanded.insert(key);
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(icon(
                                    if open {
                                        Key::ChevronDown
                                    } else {
                                        Key::ChevronRight
                                    },
                                    Size::Sm,
                                ))
                                .child(div().flex_1().min_w_0().truncate().child("More models"))
                                .child(
                                    div()
                                        .ml_auto()
                                        .typed(Type::UiSm)
                                        .text_color(t.ink_dim.opacity(0.7))
                                        .child(g.more.len().to_string()),
                                ),
                        )
                    });
                    div()
                        .when(i > 0, |el| el.child(separator(t)))
                        .child(heading(g, t))
                        .children(g.items.iter().map(&row))
                        .children(more)
                        .when(open, |el| el.children(g.more.iter().map(&row)))
                });
                let harnesses = {
                    let nav = nav.clone();
                    tracked(
                        "status:model:harnesses",
                        div()
                            .id("status:model:harnesses")
                            .relative()
                            .flex()
                            .items_center()
                            .gap(zpx(8.))
                            .px(zpx(10.))
                            .py(zpx(6.))
                            .rounded(zpx(3.))
                            .typed(Type::Body)
                            .text_color(t.ink_dim)
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                            .on_click(move |_, _, cx| {
                                let _ = nav.update(cx, |this, cx| {
                                    this.controls.open = None;
                                    this.open_settings(Section::Harnesses, None, cx);
                                });
                            })
                            .child("Harnesses")
                            .child(div().ml_auto().child(icon(Key::ChevronRight, Size::Sm))),
                    )
                };
                tracked(
                    "status:model:menu",
                    div()
                        .id("status:model:menu")
                        .relative()
                        .max_h(window.viewport_size().height * 0.6)
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(sections)
                        .child(separator(t))
                        .child(harnesses),
                )
            })
            .into_any_element()
    }

    fn effort_picker(
        &self,
        effort: &Choice,
        items: &[Item],
        interactive: bool,
        tab: &Entity<SessionTab>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let trigger = tracked(
            "status:effort",
            bar_button("status:effort", interactive, t.panel_2)
                .pl(zpx(4.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink)
                .when(self.controls.open != Some(Menu::Effort), |el| {
                    el.tooltip(tip(format!("Reasoning effort: {}", effort.label)))
                })
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink_dim)
                        .child(icon(Key::Usage, Size::Xs)),
                )
                .child(div().whitespace_nowrap().child(effort.label.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink_4)
                        .child(icon(Key::ChevronDown, Size::Xs)),
                ),
        );
        if !interactive {
            return trigger.into_any_element();
        }
        let (nav, tab) = (cx.weak_entity(), tab.clone());
        let (items, active) = (items.to_vec(), effort.active.clone());
        self.menu(Menu::Effort, "status:effort", trigger, cx)
            .min_w(zpx(160.))
            .content(move |_, _, cx| {
                let t = tokens(cx);
                let rows = items.iter().map(|item| {
                    let (nav, tab, key) = (nav.clone(), tab.clone(), item.key.clone());
                    let id = format!("status:effort:{}", item.key);
                    item_row(id, item, item.key == active, false, t).when(
                        item.disabled.is_none(),
                        |el| {
                            el.on_click(move |_, window, cx| {
                                let _ = nav.update(cx, |this, cx| {
                                    this.pick(&tab, Pick::Effort(key.clone()), window, cx)
                                });
                            })
                        },
                    )
                });
                tracked(
                    "status:effort:menu",
                    div().relative().flex().flex_col().children(rows),
                )
            })
            .into_any_element()
    }

    fn pick(
        &mut self,
        tab: &Entity<SessionTab>,
        pick: Pick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.controls.open = None;
        cx.notify();
        // The menu took focus with it; the tab's composer gets it back, and a confirm returns it there.
        if let Some(composer) = tab.read(cx).composer(cx) {
            composer.update(cx, |c, cx| c.focus(window, cx));
        }
        let plan = self.with_facts(tab, stage_of(tab, cx), cx, |picks, facts, sources| {
            controls::resolve(picks, facts, sources).plan(picks, facts, pick)
        });
        let Some(plan) = plan else {
            return;
        };
        match plan.confirm.clone() {
            None => self.apply(tab, plan, window, cx),
            Some(confirm) => self.confirm(tab.clone(), plan, confirm, window, cx),
        }
    }

    /// The app's own dialog, never a native alert.
    fn confirm(
        &mut self,
        tab: Entity<SessionTab>,
        plan: Plan,
        confirm: Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let nav = cx.weak_entity();
        window.open_dialog(cx, move |dialog, window, cx| {
            let (nav, tab, plan) = (nav.clone(), tab.clone(), plan.clone());
            let go = move |window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                let _ = nav.update(cx, |this, cx| this.apply(&tab, plan.clone(), window, cx));
            };
            sized(dialog, DialogSize::Md, window)
                .title(confirm.title)
                .child(
                    div()
                        .typed(Type::Body)
                        .text_color(tokens(cx).ink_dim)
                        .child(confirm.message.clone()),
                )
                .footer(footer(
                    |w, cx| w.close_dialog(cx),
                    "status:confirm",
                    confirm.action,
                    Variant::Primary,
                    go,
                    cx,
                ))
        });
    }

    fn apply(
        &mut self,
        tab: &Entity<SessionTab>,
        plan: Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        tab.update(cx, |t, _| t.picks = plan.picks);
        let (model, composer, id) = {
            let t = tab.read(cx);
            let id = t.session_id().map(str::to_string);
            (t.model().cloned(), t.composer(cx), id)
        };
        // The tab's next start, now or after a clear, runs on its picks as they are then.
        if let Some(composer) = composer {
            let (nav, weak) = (cx.weak_entity(), tab.downgrade());
            let launch: LaunchFor = Rc::new(move |stage, cx: &App| {
                let tab = weak.upgrade()?;
                let nav = nav.upgrade()?;
                let launch = nav
                    .read(cx)
                    .with_facts(&tab, stage, cx, |p, f, s| controls::resolve(p, f, s).launch);
                Some(launch)
            });
            composer.update(cx, |c, _| c.set_launch(launch));
        }
        match (plan.op, id, model) {
            (Some(Op::Permission { mode, in_place }), _, Some(model)) => {
                model.update(cx, |m, cx| m.apply_permission_mode(mode, in_place, cx))
            }
            (Some(Op::ClaudeModel { flag, effort, mode }), _, Some(model)) => {
                model.update(cx, |m, cx| m.apply_model(flag, effort, mode, cx))
            }
            (Some(Op::Model(model)), Some(id), _) => self.rpc(
                move |c| async move { c.set_session_model(id, Some(model)).await },
                Self::wrote,
                window,
                cx,
            ),
            (Some(Op::Effort(effort)), Some(id), _) => self.rpc(
                move |c| async move { c.set_session_effort(id, effort).await },
                Self::wrote,
                window,
                cx,
            ),
            _ => {}
        }
        cx.notify();
    }

    fn wrote(&mut self, result: Result<(), UiError>, _: &mut Window, cx: &mut Context<Self>) {
        match result {
            Ok(()) => self.sessions.update(cx, |q, cx| q.invalidate(cx)),
            Err(e) => self.fail(&e, cx),
        }
    }
}
