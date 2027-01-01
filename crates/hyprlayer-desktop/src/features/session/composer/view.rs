use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyView, App, Context, Focusable as _, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, relative,
};
use gpui_component::Disableable as _;
use gpui_component::scroll::{Scrollbar, ScrollbarMode, ScrollbarThumbStyle};
use gpui_component::tooltip::Tooltip;
use hyprlayer_models::{Harness, Stage};
use hyprlayer_ui::brand::{Brand, mark};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::input::{Enter, Escape, IndentInline, MoveDown, MoveUp, Textarea};
use hyprlayer_ui::popover::trigger as menu_tile;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::super::complete::{self, Suggestion, SuggestionKind, TriggerKind};
use super::super::handoff;
use super::super::lead_sign_in;
use super::super::store::{self, Timing};
use super::super::sync::SyncPhase;
use super::super::transcript::attachments;
use super::activity_bar::Notice;
use super::menus::{Popup, mode_icon, mode_tone};
use super::{Composer, ComposerEvent, DocChip, Panel};
use crate::format;
use crate::keymap::format_chord;
use crate::navigation::toast::keep_clear;

const INPUT_BASIS: f32 = 120.0;

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        self.set_thumb_scale(window.scale_factor());
        let thumbs = self.thumbs(cx);
        let entry = self.entry(cx);
        let busy = entry.is_some_and(|e| store::is_busy(&e.view));
        let sync = entry.and_then(|e| e.sync.as_ref());
        let notice = self.sync_notice(cx);
        let guard = sync.is_some_and(|s| s.phase == SyncPhase::Guard);
        let blocked = sync.is_some_and(|s| !s.can_send());
        let text = self.text(cx);
        let effective_text = self.effective_message_text(cx);
        let agent_block = self.agent_block(cx);
        let (prompts, slash) = (
            self.custom_prompts(cx).to_vec(),
            self.slash_commands(cx).to_vec(),
        );
        let pending_arg = complete::match_prompt(&effective_text, &self.offered(cx))
            .and_then(|(p, typed)| complete::pending_arg(p, &typed, self.project()));
        let can_submit = self.has_sendable_content(cx);
        let asking = self.question.is_some();
        let menu = self.menu(cx);
        let trigger_key = menu.as_ref().map(|(trigger, _)| trigger.key());
        if trigger_key != self.menu.last_trigger {
            self.menu.last_trigger = trigger_key;
            self.reset_menu_scroll();
        }
        if let Some((_, rows)) = &menu {
            let active = self.resolved_active(rows);
            self.menu.active = active;
            self.menu.active_id = rows.get(active).map(Suggestion::identity);
        }
        let open = menu.is_some();
        let behind = matches!(notice, Some(Notice::Behind { .. }));
        let above = notice
            .as_ref()
            .filter(|_| !behind)
            .map(|n| self.notice_view(n, window, cx));
        let strip = notice
            .as_ref()
            .filter(|_| behind)
            .map(|n| self.notice_view(n, window, cx));
        let banner = self.handoff(cx).map(|b| self.handoff_view(b, cx));
        let offer_agents = self.can_offer_agents(cx);
        let agents_loading = self.agents_loading(cx);
        let files_loading = self.files_loading();
        let dropdown = menu.map(|(trigger, rows)| {
            let active = self.menu.active;
            let row_el = |i: usize, s: &Suggestion, cx: &mut Context<Self>| {
                let id = format!("composer:suggestion:{i}");
                let identity = s.identity();
                let hover_id = identity.clone();
                let click_id = identity;
                let label = match &s.kind {
                    SuggestionKind::Command => format!("{}{}", s.sigil, s.label),
                    SuggestionKind::File | SuggestionKind::Agent { .. } => s.label.clone(),
                };
                let agent_brand = match &s.kind {
                    SuggestionKind::Agent { harness, .. } => Some(harness_brand(*harness)),
                    _ => None,
                };
                tracked(
                    id.clone(),
                    div()
                        .id(SharedString::from(id))
                        .relative()
                        .flex()
                        .items_center()
                        .gap(zpx(8.))
                        .px(zpx(12.))
                        .py(zpx(6.))
                        .cursor_pointer()
                        .map(|el| match i == active {
                            true => el.bg(t.accent.opacity(0.15)),
                            false => el.hover(move |s| s.bg(t.edge.opacity(0.5))),
                        })
                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if *hovered && this.menu.active_id.as_deref() != Some(hover_id.as_str())
                            {
                                this.menu.active = i;
                                this.menu.active_id = Some(hover_id.clone());
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.apply_identity(&click_id, window, cx)
                        }))
                        .when_some(agent_brand, |el, brand| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(t.ink_dim)
                                    .child(mark(brand, Size::Xs)),
                            )
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .when(agent_brand.is_some(), |el| {
                                    el.font_weight(FontWeight::MEDIUM)
                                })
                                .text_color(t.ink)
                                .child(label),
                        )
                        .when(!s.detail.is_empty(), |el| {
                            el.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .typed(Type::Ui)
                                    .text_color(t.ink_dim)
                                    .child(s.detail.clone()),
                            )
                        })
                        .when_some(s.badge, |el, badge| {
                            el.child(
                                div()
                                    .ml_auto()
                                    .rounded(zpx(4.))
                                    .bg(t.edge.opacity(0.6))
                                    .px(zpx(4.))
                                    .typed(Type::Label)
                                    .text_color(t.ink_dim)
                                    .child(badge.to_uppercase()),
                            )
                        }),
                )
            };
            let rem = window.rem_size();
            let len = move |v: f32| zpx(v).to_pixels(rem);
            let overflowing = self.menu.scroll.max_offset().y > Pixels::ZERO;
            let agent_count = rows
                .iter()
                .take_while(|r| matches!(r.kind, SuggestionKind::Agent { .. }))
                .count();
            let show_agents_section = trigger.kind == TriggerKind::File
                && offer_agents
                && (agent_count > 0 || agents_loading || trigger.query.is_empty());
            let file_count = rows.len().saturating_sub(agent_count);
            let mut list_children: Vec<gpui::AnyElement> = Vec::new();
            if show_agents_section {
                if agent_count > 0 {
                    for (i, s) in rows[..agent_count].iter().enumerate() {
                        list_children.push(row_el(i, s, cx).into_any_element());
                    }
                } else if agents_loading {
                    list_children.push(
                        div()
                            .px(zpx(12.))
                            .py(zpx(8.))
                            .text_color(t.ink_dim)
                            .child("Loading agents…")
                            .into_any_element(),
                    );
                } else {
                    list_children.push(
                        div()
                            .px(zpx(12.))
                            .py(zpx(8.))
                            .text_color(t.ink_dim)
                            .child("No agents")
                            .into_any_element(),
                    );
                }
                if file_count > 0 || files_loading {
                    list_children.push(
                        div()
                            .mt(zpx(4.))
                            .border_t_1()
                            .border_color(t.edge.opacity(0.6))
                            .px(zpx(12.))
                            .py(zpx(6.))
                            .typed(Type::Label)
                            .text_color(t.ink_dim)
                            .child("FILES")
                            .into_any_element(),
                    );
                    if file_count > 0 {
                        for (offset, s) in rows[agent_count..].iter().enumerate() {
                            list_children
                                .push(row_el(agent_count + offset, s, cx).into_any_element());
                        }
                    } else {
                        list_children.push(
                            div()
                                .px(zpx(12.))
                                .py(zpx(8.))
                                .text_color(t.ink_dim)
                                .child("Searching…")
                                .into_any_element(),
                        );
                    }
                }
            } else if rows.is_empty() {
                list_children.push(
                    div()
                        .px(zpx(12.))
                        .py(zpx(8.))
                        .text_color(t.ink_dim)
                        .child("Searching…")
                        .into_any_element(),
                );
            } else {
                for (i, s) in rows.iter().enumerate() {
                    list_children.push(row_el(i, s, cx).into_any_element());
                }
            }
            let header = if show_agents_section {
                div()
                    .border_b_1()
                    .border_color(t.edge.opacity(0.6))
                    .px(zpx(12.))
                    .py(zpx(6.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child("AGENTS")
                    .child(tracked(
                        "composer:menu:edit-agents",
                        div()
                            .id("composer:menu:edit-agents")
                            .relative()
                            .cursor_pointer()
                            .text_color(t.ink_dim)
                            .hover(move |s| s.text_color(t.ink))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.menu.dismissed = this.trigger(cx).map(|t| t.key());
                                cx.emit(ComposerEvent::EditAgents);
                                cx.notify();
                            }))
                            .child("EDIT AGENTS"),
                    ))
            } else {
                let title = match trigger.kind {
                    TriggerKind::Command => "SKILLS & COMMANDS",
                    TriggerKind::File => "FILES",
                };
                div()
                    .border_b_1()
                    .border_color(t.edge.opacity(0.6))
                    .px(zpx(12.))
                    .py(zpx(6.))
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(title)
            };
            div()
                .absolute()
                .bottom_full()
                .left_0()
                .mb(zpx(4.))
                .w_full()
                .max_w(zpx(448.))
                .occlude()
                .overflow_hidden()
                .rounded(zpx(8.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .shadow_lg()
                .typed(Type::Body)
                .map(keep_clear)
                .child(header)
                .child(
                    div()
                        .relative()
                        .child(
                            div()
                                .id("composer:menu")
                                .max_h(zpx(256.))
                                .overflow_y_scroll()
                                .track_scroll(&self.menu.scroll)
                                .py(zpx(4.))
                                .when(overflowing, |el| el.pr(zpx(8.)))
                                .children(list_children),
                        )
                        .child(
                            Scrollbar::vertical(&self.menu.scroll)
                                .mode(ScrollbarMode::Always)
                                .styles(move |s| {
                                    let thumb = |s: ScrollbarThumbStyle, c| {
                                        s.bg(c).width(len(4.)).inset(len(2.)).radius(len(9999.))
                                    };
                                    s.track(|s| s.bg(gpui::transparent_black()).width(len(8.)))
                                        .thumb(|s| thumb(s, t.panel_2))
                                        .thumb_hover(|s| thumb(s, t.edge))
                                        .thumb_active(|s| thumb(s, t.edge))
                                }),
                        ),
                )
        });
        let files = (!self.attachments.is_empty()).then(|| {
            let composer = cx.weak_entity();
            let remove = move |i: usize| {
                let (composer, id) = (composer.clone(), format!("composer:attachment:{i}:remove"));
                tracked(
                    id.clone(),
                    div()
                        .id(SharedString::from(id))
                        .relative()
                        .flex_shrink_0()
                        .cursor_pointer()
                        .text_color(t.ink_dim)
                        .on_click(move |_, _, cx| {
                            let _ = composer.update(cx, |this, cx| {
                                if i < this.attachments.len() {
                                    this.attachments.remove(i);
                                }
                                cx.notify();
                            });
                        })
                        .child(icon(Key::Close, Size::Xs)),
                )
            };
            tracked(
                "composer:attachments",
                div()
                    .id("composer:attachments")
                    .relative()
                    .child(attachments(
                        &self.attachments,
                        &thumbs,
                        |i, chip| {
                            tracked(
                                format!("composer:attachment:{i}"),
                                chip.relative().child(remove(i)),
                            )
                            .into_any_element()
                        },
                        cx,
                    )),
            )
        });
        let docs = self.chips(cx);
        let doc_chips = (!docs.is_empty()).then(|| {
            tracked(
                "composer:doc-chips",
                div()
                    .id("composer:doc-chips")
                    .relative()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(zpx(6.))
                    .children(docs.into_iter().map(|chip| doc_chip(chip, &t, cx))),
            )
        });
        // One `space-y-1.5 px-3 pt-2.5` wrapper, so the chips sit 6 above the attachment cards.
        let staged = (doc_chips.is_some() || files.is_some()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(zpx(6.))
                .px(zpx(12.))
                .pt(zpx(10.))
                .children(doc_chips)
                .children(files)
        });
        let paste = cx.weak_entity();
        let token_click = cx.weak_entity();
        let token_hover = cx.weak_entity();
        let hovered_token = self.hovered_token.clone();
        let colliding_tips = self.colliding_token_tips(cx);
        let warn_chip = self.session.is_none() && agent_block.as_ref().is_some_and(|b| b.tint_chip);
        let input = Textarea::new(&self.input)
            .appearance(false)
            .bordered(false)
            .typed(Type::Body)
            .line_height(zpx(20.))
            .disabled(asking)
            .on_paste(move |item, _, cx| {
                paste
                    .update(cx, |this, cx| this.paste(item, cx))
                    .unwrap_or(false)
            })
            .on_token_hover(move |event, _, cx| {
                let hovered = event.is_hovered().then(|| event.range());
                let _ = token_hover.update(cx, |this, cx| {
                    if this.hovered_token != hovered {
                        this.hovered_token = hovered;
                        cx.notify();
                    }
                });
            })
            .on_token_click(move |event, window, cx| {
                let range = event.range();
                let _ = token_click.update(cx, |this, cx| this.remove_token(range, window, cx));
            })
            .token(move |ctx, _, cx| {
                let t = tokens(cx);
                let is_hovered = hovered_token.as_ref() == Some(&ctx.range());
                let label = ctx.token().label().clone();
                let tip_name = colliding_tips
                    .get(ctx.token().id().as_str())
                    .cloned()
                    .unwrap_or_else(|| label.to_string());
                let glyph = if is_hovered { Key::Close } else { Key::Agents };
                let chip_id = format!("composer:agent-chip:{}", ctx.token().id());
                tracked(
                    chip_id.clone(),
                    div()
                        .id(SharedString::from(chip_id))
                        .relative()
                        .h(zpx(20.))
                        .max_w(zpx(180.))
                        .px(zpx(6.))
                        .gap(zpx(4.))
                        .rounded(zpx(4.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .typed(Type::Ui)
                        .map(|el| match (warn_chip, ctx.is_selected()) {
                            (true, _) => el
                                .bg(t.warn.opacity(0.15))
                                .border_1()
                                .border_color(t.warn.opacity(0.45))
                                .text_color(t.warn_ink),
                            (false, true) => el
                                .bg(t.accent.opacity(0.2))
                                .border_1()
                                .border_color(t.accent.opacity(0.5))
                                .text_color(t.ink),
                            (false, false) => el.bg(t.edge).text_color(t.ink),
                        })
                        .tooltip(hyprlayer_ui::track::tip(tip_name))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(if warn_chip { t.warn_ink } else { t.ink_dim })
                                .child(icon(glyph, Size::Xs)),
                        )
                        .child(div().min_w_0().truncate().child(label)),
                )
            });
        let now = format::now_ms();
        let status = self
            .activity_bar
            .read(cx)
            .is_shown()
            .then(|| self.activity_bar.clone());
        let tasks = self.background(cx).to_vec();
        let chip = (!tasks.is_empty()).then(|| self.background_popover(&tasks, now, cx));
        let started = self.session.is_some();
        let sends_now = (self.session.as_ref()).is_some_and(|m| m.read(cx).sends_now(cx));
        let send_title: SharedString = match (started, busy) {
            (false, _) => "Start session".into(),
            (true, true) if sends_now => {
                let key = |chord| format_chord(chord, cfg!(target_os = "macos"));
                format!(
                    "Queue ({}) or send now ({})",
                    key("enter"),
                    key("mod+enter")
                )
                .into()
            }
            (true, true) => "Queue message".into(),
            (true, false) => "Send".into(),
        };
        let sendable = can_submit
            && agent_block.is_none()
            && pending_arg.is_none()
            && !asking
            && (self.clearing || !blocked)
            && !self.waiting();
        let focused = self
            .input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx);
        let border = match (guard, behind, focused) {
            (true, _, _) => t.warn.opacity(0.5),
            (false, true, true) => t.info.opacity(0.6),
            (false, true, false) => t.info.opacity(0.4),
            (false, false, true) => t.accent.opacity(0.5),
            (false, false, false) => t.edge,
        };
        let tile = |id: &'static str| {
            div()
                .id(id)
                .relative()
                .size(zpx(32.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(6.))
        };
        let ghost = |id: &'static str| {
            tile(id)
                .cursor_pointer()
                .text_color(t.ink_dim)
                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
        };
        let (mode_bg, mode_ink) = mode_tone(self.stage, &t);
        let (stage, harness) = (self.stage, self.harness_for(cx));
        let mode_tile = tracked(
            "composer:mode",
            tile("composer:mode")
                .bg(mode_bg)
                .text_color(mode_ink)
                .cursor_pointer()
                .hover(|s| s.opacity(0.8))
                .when(self.open != Popup::Mode, |el| {
                    el.tooltip(move |window, cx| mode_tooltip(stage, harness, window, cx))
                })
                .child(icon(mode_icon(self.stage), Size::Md)),
        );
        let mode = self.menu_popover(Popup::Mode, menu_tile(mode_tile), Anchor::BottomLeft, cx);
        let goal = (started || self.panel.is_none()).then(|| {
            tracked(
                "composer:goal",
                ghost("composer:goal")
                    .tooltip(|window, cx| Tooltip::new("Run until a goal is met").build(window, cx))
                    .on_click(cx.listener(|this, _, _, cx| this.goal(cx)))
                    .child(icon(Key::Goal, Size::Md)),
            )
        });
        let ready = matches!(self.handoff(cx), Some(handoff::Banner::Ready(_)));
        let clear = (started && self.panel != Some(Panel::Past)).then(|| {
            let tip = match ready {
                true => "Clear context and resume from the handoff doc",
                false => "Clear context, ending this conversation to start fresh",
            };
            let button = match ready {
                true => tile("composer:clear")
                    .cursor_pointer()
                    .text_color(t.warn_ink)
                    .border_1()
                    .border_color(t.warn.opacity(0.5))
                    .hover(move |s| s.bg(t.warn.opacity(0.1))),
                false => ghost("composer:clear"),
            };
            tracked(
                "composer:clear",
                button
                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ComposerEvent::Clear)))
                    .child(icon(Key::Clear, Size::Md)),
            )
        });
        let attach_tile = tracked(
            "composer:attach",
            ghost("composer:attach")
                .when(self.open != Popup::Attach, |el| {
                    el.tooltip(|window, cx| Tooltip::new("Attach context").build(window, cx))
                })
                .child(icon(Key::Add, Size::Md)),
        );
        let attach = self.menu_popover(
            Popup::Attach,
            menu_tile(attach_tile),
            Anchor::BottomRight,
            cx,
        );
        let stop = busy.then(|| {
            tracked(
                "composer:stop",
                tile("composer:stop")
                    .cursor_pointer()
                    .border_1()
                    .border_color(t.bad.opacity(0.4))
                    .bg(t.bad.opacity(0.1))
                    .text_color(t.bad)
                    .hover(move |s| s.bg(t.bad.opacity(0.2)))
                    .tooltip(|window, cx| {
                        Tooltip::new("Stop the current turn (interrupt, then force-stop if it doesn't respond)")
                            .build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.focus(window, cx);
                        this.update_session(cx, |m, cx| m.stop(cx));
                    }))
                    .child(icon(Key::Stop, Size::Md)),
            )
        });
        let send = tracked(
            "composer:send",
            tile("composer:send")
                .map(|el| match sendable {
                    true => el
                        .cursor_pointer()
                        .bg(t.accent)
                        .text_color(t.accent_ink)
                        .hover(move |s| s.bg(t.accent.opacity(0.9)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.focus(window, cx);
                            this.submit(Timing::NextStep, window, cx)
                        })),
                    false => el.bg(t.edge.opacity(0.7)).text_color(t.ink_dim),
                })
                .tooltip(move |window, cx| Tooltip::new(send_title.clone()).build(window, cx))
                .child(icon(
                    if self.waiting() {
                        Key::Loading
                    } else {
                        Key::Send
                    },
                    Size::Md,
                )),
        );
        div().px(zpx(16.)).pb(zpx(16.)).pt(zpx(8.)).child(
            div()
                .relative()
                .mx_auto()
                .w(relative(0.9))
                .flex()
                .flex_col()
                .map(keep_clear)
                .children(self.lead_signed_out(cx).then(|| {
                    let retry = cx.listener(|this, _, window, cx| this.retry_lead(window, cx));
                    div().mb(zpx(8.)).child(lead_sign_in::card(
                        "composer:lead-sign-in",
                        Box::new(retry),
                        &self.connection,
                        &self.io,
                        cx,
                    ))
                }))
                .when_some(
                    self.error.clone().filter(|e| !lead_sign_in::needed(e)),
                    |el, e| {
                        el.child(
                            div()
                                .mb(zpx(8.))
                                .typed(Type::Ui)
                                .child(div().text_color(t.bad).child(e.message))
                                .children(
                                    e.remedy
                                        .map(|remedy| div().text_color(t.ink_dim).child(remedy)),
                                ),
                        )
                    },
                )
                .when_some(banner, |el, b| el.child(b))
                .when_some(self.question.clone(), |el, q| el.child(q))
                .when_some(above, |el, n| el.child(n))
                .children(super::super::cards::above_composer(
                    &prompts,
                    &complete::offered(&prompts, self.project(), &slash),
                    self.project(),
                    &text,
                    Self::set_text,
                    cx,
                ))
                .when_some(agent_block, |el, block| {
                    let remove_range = self.active_chat_token(cx).map(|(r, _, _)| r);
                    el.child(tracked(
                        "composer:agent-warn",
                        div()
                            .id("composer:agent-warn")
                            .relative()
                            .mb(zpx(6.))
                            .px(zpx(8.))
                            .flex()
                            .items_center()
                            .gap(zpx(6.))
                            .typed(Type::Ui)
                            .text_color(t.warn_ink)
                            .child(div().flex_shrink_0().child(icon(Key::Warning, Size::Xs)))
                            .child(div().min_w_0().truncate().child(block.message))
                            .when(block.can_allow_network, |el| {
                                el.child(tracked(
                                    "composer:agent-warn:allow-network",
                                    div()
                                        .id("composer:agent-warn:allow-network")
                                        .relative()
                                        .ml(zpx(4.))
                                        .flex_shrink_0()
                                        .rounded(zpx(4.))
                                        .px(zpx(2.))
                                        .cursor_pointer()
                                        .track_focus(&self.allow_network_focus)
                                        .text_color(t.info)
                                        .focus_visible(move |s| s.bg(t.accent_soft))
                                        .hover(|s| s.underline())
                                        .on_key_down(cx.listener(
                                            |this, e: &gpui::KeyDownEvent, window, cx| {
                                                if matches!(
                                                    e.keystroke.key.as_str(),
                                                    "enter" | "space"
                                                ) {
                                                    cx.stop_propagation();
                                                    this.allow_network_for_chat(window, cx);
                                                }
                                            },
                                        ))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.allow_network_for_chat(window, cx);
                                        }))
                                        .child("Allow network"),
                                ))
                            })
                            .when(!block.can_allow_network && block.removable, |el| {
                                el.when_some(remove_range, |el, range| {
                                    let key_range = range.clone();
                                    el.child(tracked(
                                        "composer:agent-warn:remove",
                                        div()
                                            .id("composer:agent-warn:remove")
                                            .relative()
                                            .ml(zpx(4.))
                                            .flex_shrink_0()
                                            .rounded(zpx(4.))
                                            .px(zpx(2.))
                                            .cursor_pointer()
                                            .tab_index(0)
                                            .text_color(t.info)
                                            .focus_visible(move |s| s.bg(t.accent_soft))
                                            .hover(|s| s.underline())
                                            .on_key_down(cx.listener(
                                                move |this, e: &gpui::KeyDownEvent, window, cx| {
                                                    if matches!(
                                                        e.keystroke.key.as_str(),
                                                        "enter" | "space"
                                                    ) {
                                                        cx.stop_propagation();
                                                        this.remove_token(
                                                            key_range.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                },
                                            ))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.remove_token(range.clone(), window, cx)
                                            }))
                                            .child("Remove it"),
                                    ))
                                })
                            }),
                    ))
                })
                .when_some(status, |el, bar| el.child(bar))
                .child(tracked(
                    "composer:box",
                    div()
                        .id("composer")
                        .relative()
                        .flex()
                        .flex_col()
                        .rounded(zpx(8.))
                        .border_1()
                        .border_color(border)
                        .bg(t.panel_2)
                        // `Composer > Input` binds transcript scroll keys to any nested `Input`;
                        // keep unrelated inputs (such as `Question`) outside this container.
                        .key_context("Composer")
                        .capture_action(cx.listener(move |this, _: &MoveUp, _, cx| {
                            if open {
                                this.step_menu(-1, cx);
                                cx.stop_propagation();
                            }
                        }))
                        .capture_action(cx.listener(move |this, _: &MoveDown, _, cx| {
                            if open {
                                this.step_menu(1, cx);
                                cx.stop_propagation();
                            }
                        }))
                        .capture_action(cx.listener(move |this, _: &Enter, window, cx| {
                            if open
                                && let Some((_, rows)) = this.menu(cx)
                                && !rows.is_empty()
                            {
                                cx.stop_propagation();
                                let idx = this.resolved_active(&rows);
                                this.apply(idx, window, cx);
                            }
                        }))
                        .capture_action(cx.listener(move |this, _: &IndentInline, window, cx| {
                            if open
                                && let Some((_, rows)) = this.menu(cx)
                                && !rows.is_empty()
                            {
                                cx.stop_propagation();
                                let idx = this.resolved_active(&rows);
                                this.apply(idx, window, cx);
                            }
                        }))
                        // A menu closes before Esc reaches the turn.
                        .capture_action(cx.listener(move |this, _: &Escape, _, cx| {
                            match (this.open, open) {
                                (Popup::None, false) => return,
                                (Popup::None, true) => {
                                    this.menu.dismissed = this.trigger(cx).map(|t| t.key())
                                }
                                _ => this.open = Popup::None,
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        // A submitting textarea passes Enter up; unhandled, the key then reaches the
                        // text as a newline, which stays in a draft the send keeps.
                        .on_action(cx.listener(|_, _: &Enter, _, _| {}))
                        // With no turn to stop, Esc goes on to `Dismiss`, as `LeadDock`'s minimize hears it.
                        .on_action(cx.listener(|this, _: &Escape, _, cx| {
                            if !this.interrupt(cx) {
                                cx.propagate();
                            }
                        }))
                        .child(self.drawer.clone())
                        .when_some(strip, |el, s| el.child(s))
                        .when_some(dropdown, |el, d| {
                            el.child(hyprlayer_ui::popover::layer(
                                hyprlayer_ui::popover::Layer::Page,
                                d,
                            ))
                        })
                        .when_some(staged, |el, c| el.child(c))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_end()
                                .justify_end()
                                .gap(zpx(4.))
                                .pr(zpx(4.))
                                .children(self.panel.is_none().then(|| {
                                    div().flex_shrink_0().pb(zpx(4.)).pl(zpx(4.)).child(mode)
                                }))
                                .child(tracked(
                                    "composer:input",
                                    div()
                                        .relative()
                                        .flex_1()
                                        .flex_basis(zpx(INPUT_BASIS))
                                        .min_w_0()
                                        .px(zpx(2.))
                                        .py(zpx(2.))
                                        .typed(Type::Body)
                                        .child(input),
                                ))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .max_w_full()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_end()
                                        .gap(zpx(4.))
                                        .pb(zpx(4.))
                                        .when_some(pending_arg, |el, arg| {
                                            el.child(
                                                div()
                                                    .typed(Type::Meta)
                                                    .text_color(t.ink_dim)
                                                    .child(format!("‹{arg}›")),
                                            )
                                        })
                                        .when_some(chip, |el, c| el.child(c))
                                        .children(goal)
                                        .when_some(clear, |el, c| el.child(c))
                                        .child(attach)
                                        .when_some(stop, |el, s| el.child(s))
                                        .child(send),
                                ),
                        ),
                )),
        )
    }
}

/// `RoleIcon`: a research or plan doc takes its stage's glyph, anything else the doc glyph.
fn role_icon(role: &str) -> Key {
    match role {
        "research" => mode_icon(Stage::Research),
        "plan" => mode_icon(Stage::Plan),
        _ => Key::Doc,
    }
}

/// `WorkstreamDocChips`' chip. Tests click a plan's by `plan-chip:<path>`.
fn doc_chip(chip: DocChip, t: &Tokens, cx: &mut Context<Composer>) -> impl IntoElement + use<> {
    let DocChip {
        path,
        title,
        role,
        suggested,
    } = chip;
    let id = match role.as_str() {
        "plan" => format!("plan-chip:{path}"),
        _ => format!("doc-chip:{path}"),
    };
    let (ink, ink_dim) = (t.ink, t.ink_dim);
    let open = path.clone();
    let detach_id = format!("doc-detach:{path}");
    let tip = match suggested {
        true => "Dismiss suggestion",
        false => "Detach from this tab",
    };
    let detach = tracked(
        detach_id.clone(),
        div()
            .id(SharedString::from(detach_id))
            .relative()
            .flex_none()
            .size(zpx(20.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(zpx(4.))
            .hover(move |s| s.bg(t.edge).text_color(ink))
            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(ComposerEvent::DetachDoc(path.clone()))
            }))
            .child(icon(Key::Close, Size::Xs)),
    );
    let tag = suggested.then(|| {
        let tag_id = format!("doc-suggested:{open}");
        tracked(
            tag_id.clone(),
            div()
                .id(SharedString::from(tag_id))
                .relative()
                .flex_none()
                .px(zpx(4.))
                .py(zpx(2.))
                .rounded(zpx(4.))
                .typed(Type::UiSm)
                .text_color(t.ink_dim.opacity(0.6))
                .child("Suggested"),
        )
    });
    tracked(
        id.clone(),
        div()
            .id(SharedString::from(id))
            .relative()
            .flex()
            .items_center()
            .gap(zpx(4.))
            // `py-1` around a 16.875 line, plus the border.
            .h(zpx(27.))
            .pl(zpx(6.))
            .pr(zpx(2.))
            .max_w(zpx(224.))
            .rounded(zpx(6.))
            .border_1()
            .when(suggested, |el| el.border_dashed())
            .border_color(match suggested {
                true => t.edge.opacity(0.7),
                false => t.edge,
            })
            .bg(t.panel_2)
            .cursor_pointer()
            .typed(Type::Ui)
            .text_color(ink_dim)
            .hover(move |s| s.text_color(ink))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(ComposerEvent::OpenDoc(open.clone()))))
            .child(
                div()
                    .flex_none()
                    .text_color(t.accent)
                    .child(icon(role_icon(&role), Size::Xs)),
            )
            .child(div().min_w_0().truncate().child(title))
            .children(tag)
            .child(detach),
    )
}

fn harness_brand(harness: Harness) -> Brand {
    match harness {
        Harness::Claude => Brand::Claude,
        Harness::Codex => Brand::OpenAi,
        Harness::Opencode => Brand::OpenCode,
        Harness::Antigravity => Brand::Antigravity,
    }
}

/// The mode tile's tooltip: the mode, its step in the spec flow, and what its harness lets it do.
fn mode_tooltip(stage: Stage, harness: Harness, window: &mut Window, cx: &mut App) -> AnyView {
    let (label, purpose, rules) = (
        format::stage_label(stage),
        format::mode_purpose(stage),
        format::mode_rules(stage, harness),
    );
    Tooltip::element(move |_, cx| {
        let dim = tokens(cx).ink_dim;
        tracked_with(
            || format!("tooltip:{label}. {purpose}. {rules}"),
            div()
                .relative()
                .flex()
                .flex_col()
                .max_w(zpx(260.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
                .child(purpose)
                .child(div().text_color(dim).child(rules)),
        )
    })
    .build(window, cx)
}
