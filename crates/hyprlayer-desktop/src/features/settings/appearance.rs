//! Appearance (`AppearanceSettings.tsx`): the eight themes, zoom, text size, the Interface and
//! Code fonts and the terminal font size. Machine-local, so it works without a server.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Context, ElementId, Entity, HighlightStyle, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledText, WeakEntity, Window, canvas, div,
};
use hyprlayer_core::omarchy::OmarchyTheme;
use hyprlayer_ui::critter::{self, Role};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Mode, Named, Tokens, rgb_hex, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::ui::{self, pick};
use super::{Ctx, Tab};
use crate::appearance::{
    Appearance, CritterChoice, MonoFont, SansFont, TERMINAL_FONT_DEFAULT, TERMINAL_FONT_MAX,
    TERMINAL_FONT_MIN, TextSize, ThemeMode, VoltTone,
};
use crate::navigation::Navigation;

pub struct AppearanceTab {
    nav: WeakEntity<Navigation>,
    menus: Entity<ui::Menus>,
    scroll: ScrollHandle,
    reveal_critters: Rc<Cell<bool>>,
}

impl AppearanceTab {
    pub fn new(ctx: &Ctx, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        if let Some(nav) = ctx.nav.upgrade() {
            cx.observe(&nav, |_, _, cx| cx.notify()).detach();
            let bar = nav.read(cx).omarchy_bar.clone();
            cx.observe(&bar, |_, _, cx| cx.notify()).detach();
            bar.update(cx, |bar, cx| bar.refresh(cx));
        }
        cx.subscribe(
            &ctx.connection,
            |this, _, _: &crate::connection::Focused, cx| {
                if let Some(bar) = this.omarchy_bar(cx) {
                    bar.update(cx, |bar, cx| bar.refresh(cx));
                }
            },
        )
        .detach();
        Self {
            nav: ctx.nav.clone(),
            menus: ctx.menus.clone(),
            scroll: ctx.scroll.clone(),
            reveal_critters: ctx.reveal_critters.clone(),
        }
    }

    fn omarchy_bar(&self, cx: &App) -> Option<Entity<crate::omarchy_bar::OmarchyBar>> {
        let nav = self.nav.upgrade()?;
        let bar = nav.read(cx).omarchy_bar.clone();
        bar.read(cx).visible().then_some(bar)
    }

    fn state(&self, cx: &App) -> Option<(Appearance, Mode, Option<OmarchyTheme>, critter::Set)> {
        let nav = self.nav.upgrade()?;
        let nav = nav.read(cx);
        Some((
            nav.appearance.clone(),
            nav.os,
            nav.omarchy.clone(),
            nav.critter_set(),
        ))
    }
}

fn set(nav: &WeakEntity<Navigation>, change: impl FnOnce(&mut Appearance), cx: &mut App) {
    if let Some(nav) = nav.upgrade() {
        nav.update(cx, |n, cx| n.set_appearance(change, cx));
    }
}

fn swatch(
    mode: ThemeMode,
    volt_tone: VoltTone,
    os: Mode,
    omarchy: Option<&OmarchyTheme>,
) -> [Hsla; 3] {
    let t = match mode {
        ThemeMode::Volt => Tokens::volt(volt_tone.resolve(os)),
        ThemeMode::System => Tokens::for_mode(os),
        ThemeMode::Light => Tokens::light(),
        ThemeMode::Claude => Tokens::derived(&Named::Claude.palette(), false),
        ThemeMode::Cobalt => Tokens::derived(&Named::Cobalt.palette(), false),
        ThemeMode::Matrix => Tokens::derived(&Named::Matrix.palette(), false),
        ThemeMode::Solarized => Tokens::derived(&Named::Solarized.palette(), false),
        ThemeMode::Omarchy => omarchy.map_or_else(|| Tokens::for_mode(os), crate::omarchy::tokens),
        ThemeMode::Dark => Tokens::dark(),
    };
    [t.surface, t.panel_2, t.accent]
}

impl Render for AppearanceTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some((a, os, omarchy, critter_set)) = self.state(cx) else {
            return div();
        };
        let show_omarchy = omarchy.is_some() || a.theme == ThemeMode::Omarchy;
        let themes = ThemeMode::ALL
            .into_iter()
            .filter(|m| show_omarchy || *m != ThemeMode::Omarchy)
            .map(|mode| {
                let active = a.theme == mode;
                let suffix = (mode == ThemeMode::Omarchy).then(|| {
                    omarchy
                        .as_ref()
                        .map_or("not detected".to_string(), |o| o.name.clone())
                });
                let label = match suffix {
                    Some(s) => {
                        let head = mode.label();
                        let text = format!("{head} {s}");
                        let range = head.len()..text.len();
                        StyledText::new(text).with_highlights([(
                            range,
                            HighlightStyle {
                                color: Some(t.ink_dim),
                                ..Default::default()
                            },
                        )])
                    }
                    None => StyledText::new(mode.label()),
                };
                let nav = self.nav.clone();
                let id: SharedString = format!("settings:theme:{}", mode.id()).into();
                tracked(
                    id.clone(),
                    div()
                        .id(ElementId::Name(id))
                        .relative()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(zpx(12.0))
                        .px(zpx(12.0))
                        .py(zpx(8.0))
                        .rounded(zpx(6.0))
                        .border_1()
                        .typed(Type::Body)
                        .cursor_pointer()
                        .map(|el| {
                            if active {
                                el.border_color(t.accent).bg(t.panel_2).text_color(t.ink)
                            } else {
                                el.border_color(t.edge)
                                    .text_color(t.ink_dim)
                                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                            }
                        })
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .overflow_hidden()
                                .rounded(zpx(4.0))
                                .border_1()
                                .border_color(t.edge)
                                .children(
                                    swatch(mode, a.volt_tone, os, omarchy.as_ref())
                                        .map(|c| div().size(zpx(20.0)).bg(c)),
                                ),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .on_click(move |_, _, cx| set(&nav, |a| a.set_theme(mode), cx)),
                )
            });

        let nav = self.nav.clone();
        let volt_tones: Vec<(&str, &str)> = VoltTone::ALL
            .iter()
            .map(|tone| (tone.id(), tone.label()))
            .collect();
        let volt_tone = ui::segmented(
            "settings:volt-tone",
            &volt_tones,
            a.volt_tone.id(),
            pick(move |v, _, cx| {
                if let Some(tone) = VoltTone::ALL.into_iter().find(|t| t.id() == v) {
                    set(&nav, |a| a.set_volt_tone(tone), cx);
                }
            }),
            Ground::Panel,
            cx,
        );

        let nav = self.nav.clone();
        let critter_choices: Vec<(&str, &str)> = CritterChoice::ALL
            .iter()
            .map(|c| (c.id(), c.label()))
            .collect();
        let critter_picker = ui::segmented(
            "settings:critters",
            &critter_choices,
            a.critters.id(),
            pick(move |v, _, cx| {
                if let Some(choice) = CritterChoice::ALL.into_iter().find(|c| c.id() == v) {
                    set(&nav, |a| a.critters = choice, cx);
                    if choice != CritterChoice::MatchTheme
                        && let Some(tour) = nav
                            .upgrade()
                            .and_then(|n| n.read(cx).tour.clone())
                            .and_then(|t| t.upgrade())
                    {
                        tour.update(cx, |t, cx| t.mark_critter_choice_picked(cx));
                    }
                }
            }),
            Ground::Panel,
            cx,
        );
        let preview_robots = [
            (Role::Implementer, 0, t.stages.implement),
            (Role::Validator, 2, t.stages.validate),
            (Role::Reviewer, 5, t.stages.plan),
            (Role::Explorer, 6, t.stages.ship),
        ]
        .into_iter()
        .map(|(role, slot, stage_hue)| {
            let hue = match critter_set {
                critter::Set::Ring => stage_hue,
                critter::Set::Classic | critter::Set::SciFi => t.critters.pick(slot),
            };
            div()
                .flex_none()
                .size(zpx(critter::SCIFI_SIZE))
                .flex()
                .items_center()
                .justify_center()
                .child(critter::preview(critter_set, role, hue, &t))
        });
        let critters_control = div()
            .flex()
            .items_center()
            .gap(zpx(20.0))
            .child(tracked(
                "settings:critters-preview",
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .children(preview_robots),
            ))
            .child(critter_picker);

        let nav = self.nav.clone();
        let zoom = ui::stepper(
            "settings:zoom",
            format!("{}%", (a.zoom_factor() * 100.0).round()),
            (
                a.zoom_level() > 0,
                a.zoom_step(true) > a.zoom_level(),
                a.zoom == 0,
            ),
            pick(move |which, _, cx| {
                set(
                    &nav,
                    |a| {
                        a.zoom = match which {
                            "inc" => a.zoom_step(true),
                            "dec" => a.zoom_step(false),
                            _ => 0,
                        }
                    },
                    cx,
                )
            }),
            cx,
        );
        let nav = self.nav.clone();
        let sizes: Vec<(&str, &str)> = TextSize::ALL
            .iter()
            .map(|s| (text_size_id(*s), s.label()))
            .collect();
        let text_size = ui::segmented(
            "settings:text-size",
            &sizes,
            text_size_id(a.text_size),
            pick(move |v, _, cx| {
                if let Some(size) = TextSize::ALL.into_iter().find(|s| text_size_id(*s) == v) {
                    set(&nav, |a| a.text_size = size, cx);
                }
            }),
            Ground::Panel,
            cx,
        );
        let nav = self.nav.clone();
        let interface_font = ui::select(
            "settings:interface-font",
            a.sans_font.id(),
            SansFont::ALL
                .iter()
                .map(|f| ui::Choice::new(f.id(), f.face().label))
                .collect(),
            false,
            &self.menus,
            pick(move |v, _, cx| {
                if let Some(f) = SansFont::ALL.into_iter().find(|f| f.id() == v) {
                    set(&nav, |a| a.sans_font = f, cx);
                }
            }),
            cx,
        )
        .min_w(zpx(176.0));
        let nav = self.nav.clone();
        let code_font = ui::select(
            "settings:code-font",
            a.mono_font.id(),
            MonoFont::ALL
                .iter()
                .map(|f| ui::Choice::new(f.id(), f.face().label))
                .collect(),
            false,
            &self.menus,
            pick(move |v, _, cx| {
                if let Some(f) = MonoFont::ALL.into_iter().find(|f| f.id() == v) {
                    set(&nav, |a| a.mono_font = f, cx);
                }
            }),
            cx,
        )
        .min_w(zpx(176.0));
        let nav = self.nav.clone();
        let size = a.terminal_font_size;
        let terminal = ui::stepper(
            "settings:terminal-font",
            format!("{size}px"),
            (
                size > TERMINAL_FONT_MIN,
                size < TERMINAL_FONT_MAX,
                size == TERMINAL_FONT_DEFAULT,
            ),
            pick(move |which, _, cx| {
                set(
                    &nav,
                    |a| {
                        a.terminal_font_size = match which {
                            "inc" => a.terminal_font_size + 1,
                            "dec" => a.terminal_font_size - 1,
                            _ => TERMINAL_FONT_DEFAULT,
                        }
                    },
                    cx,
                )
            }),
            cx,
        );

        let omarchy_bar_row = self.omarchy_bar(cx).map(|bar| {
            let state = bar.read(cx);
            let on = state.status.on;
            let disabled = state.busy() || !state.status.can_toggle;
            let detail = state.status.note.as_ref().map(|note| {
                ui::note(note.clone(), state.status.note_is_error, cx).into_any_element()
            });
            let toggle_bar = bar.clone();
            let control = ui::switch(
                "settings:omarchy-bar",
                on,
                disabled,
                ui::click(move |_, cx| {
                    toggle_bar.update(cx, |bar, cx| bar.toggle(cx));
                }),
                cx,
            );
            tracked(
                "settings:omarchy-bar-row",
                div()
                    .relative()
                    .border_t_1()
                    .border_color(t.edge_2)
                    .child(ui::row_with(
                        "Show Hyprlayer in the Omarchy bar",
                        detail,
                        control,
                        cx,
                    )),
            )
        });

        div()
            .flex()
            .flex_col()
            .gap(zpx(14.0))
            .child(
                ui::card(cx)
                    .child(ui::card_title("Theme", cx).mb(zpx(12.0)))
                    .child(ui::card_desc(
                        "“System” and “Volt” on Auto follow your OS light or dark setting.",
                        cx,
                    ))
                    .child(
                        div()
                            .mt(zpx(12.0))
                            .grid()
                            .grid_cols(3)
                            .gap(zpx(8.0))
                            .children(themes),
                    )
                    .when(a.theme == ThemeMode::Volt, |el| {
                        el.child(
                            div()
                                .mt(zpx(12.0))
                                .border_t_1()
                                .border_color(t.edge_2)
                                .child(ui::row("Appearance", None, volt_tone, cx)),
                        )
                    })
                    .child({
                        let (reveal, scroll) = (self.reveal_critters.clone(), self.scroll.clone());
                        let into_view = canvas(
                            move |bounds, window, _| {
                                if !reveal.replace(false) {
                                    return;
                                }
                                let view = scroll.bounds();
                                let pad = zpx(24.0).to_pixels(window.rem_size());
                                let below = bounds.bottom() - view.bottom() + pad;
                                let above = view.top() - bounds.top() + pad;
                                let offset = scroll.offset();
                                if below > gpui::px(0.0) {
                                    let y = (offset.y - below).max(-scroll.max_offset().y);
                                    scroll.set_offset(gpui::point(offset.x, y));
                                    window.refresh();
                                } else if above > gpui::px(0.0) {
                                    let y = (offset.y + above).min(gpui::px(0.0));
                                    scroll.set_offset(gpui::point(offset.x, y));
                                    window.refresh();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0();
                        tracked(
                            "settings:critters-row",
                            div()
                                .relative()
                                .when(a.theme != ThemeMode::Volt, |el| el.mt(zpx(12.0)))
                                .border_t_1()
                                .border_color(t.edge_2)
                                .child(into_view)
                                .child(ui::row("Critters", None, critters_control, cx)),
                        )
                    })
                    .children(omarchy_bar_row),
            )
            .child(
                ui::card(cx)
                    .child(ui::card_title("Display", cx))
                    .child(ui::rows(
                        [
                            ui::row(
                                "Zoom",
                                Some("Scales everything in the window on this computer."),
                                zoom,
                                cx,
                            )
                            .into_any_element(),
                            ui::row(
                                "Text size",
                                Some("Text only; spacing and the terminal keep their size."),
                                text_size,
                                cx,
                            )
                            .into_any_element(),
                            ui::row("Interface font", None, interface_font, cx).into_any_element(),
                            ui::row(
                                "Code font",
                                Some("Code, the terminal, and metadata labels."),
                                code_font,
                                cx,
                            )
                            .into_any_element(),
                            ui::row(
                                "Terminal font size",
                                Some("Separate from zoom and text size."),
                                terminal,
                                cx,
                            )
                            .into_any_element(),
                        ],
                        cx,
                    )),
            )
    }
}

fn text_size_id(size: TextSize) -> &'static str {
    match size {
        TextSize::Small => "small",
        TextSize::Default => "default",
        TextSize::Large => "large",
        TextSize::Larger => "larger",
    }
}

impl Tab for AppearanceTab {
    fn dump(&self, cx: &App) -> Value {
        let Some((a, os, omarchy, critter_set)) = self.state(cx) else {
            return Value::Null;
        };
        json!({
            "theme": a.theme.id(),
            "voltTone": a.volt_tone.id(),
            "critters": a.critters.id(),
            "crittersSet": critter_set.id(),
            "themes": ThemeMode::ALL
                .into_iter()
                .filter(|m| omarchy.is_some() || a.theme == ThemeMode::Omarchy || *m != ThemeMode::Omarchy)
                .map(|m| json!({ "id": m.id(), "swatch": swatch(m, a.volt_tone, os, omarchy.as_ref()).map(rgb_hex) }))
                .collect::<Vec<_>>(),
            "zoom": a.zoom,
            "textSize": text_size_id(a.text_size),
            "sansFont": a.sans_font.id(),
            "monoFont": a.mono_font.id(),
            "terminalFontSize": a.terminal_font_size,
            "omarchyBar": self.omarchy_bar(cx).map(|bar| bar.read(cx).dump()),
        })
    }
}
