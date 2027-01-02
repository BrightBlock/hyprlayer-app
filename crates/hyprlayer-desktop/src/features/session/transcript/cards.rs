use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, TextOverflow, canvas,
    div, relative,
};
use hyprlayer_client::session::transcript::ToolResult;
use hyprlayer_core::SessionState;
use hyprlayer_ui::button::{Look, Scale, web_button, web_button_state};
use hyprlayer_ui::icon::{Key, Size, icon, spinner};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use hyprlayer_ui::{fonts, markdown};

use super::super::lead_sign_in;
use super::super::model::SignInAt;
use super::super::rows::{Ask, Body, Permission, Plan, Row, Sent, Status, Tool};
use super::super::store::QueuedMessage;
use super::super::subagents::Left;
use super::image_cache::Picture;
use super::widgets::{
    attachments, card_title, chevron, file_card, file_chip, gap, notice, q_card, rule, status_dot,
    step,
};
use super::{PLAN_ICON, Transcript, TranscriptEvent, harness_label};

impl Transcript {
    fn tool_header(
        &self,
        id: &str,
        tool: &Tool,
        extra: Option<String>,
        hover_chevron: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let key = format!("{id}#toggle");
        let file = tool.file.clone();
        step(&key, cx)
            .on_click(self.toggler(id.to_string(), cx))
            .child(status_dot(tool.status, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .when(file.is_some(), |el| el.gap(zpx(8.)))
                    .font_family(fonts::mono().family)
                    .child(
                        div()
                            .max_w(relative(0.6))
                            .flex_shrink_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(tool.label.clone()),
                    )
                    .when_some(file, |el, file| {
                        el.child(file_card(
                            id,
                            &tool.tool_use_id,
                            &file,
                            tool.has_diff,
                            &self.diffs,
                            &self.model,
                            cx,
                        ))
                    })
                    .when(!tool.args.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .min_w_0()
                                .text_color(t.ink_dim)
                                .child("(")
                                // GPUI keeps a cut text's box wider than the text, so ")" rides
                                // in both the text and the ellipsis to stay against them.
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_overflow(TextOverflow::Truncate("…)".into()))
                                        .child(format!("{})", tool.args)),
                                ),
                        )
                    }),
            )
            .when_some(extra, |el, extra| {
                el.child(div().flex_shrink_0().text_color(t.ink_dim).child(extra))
            })
            .child(chevron(open, hover_chevron.then_some(key.as_str()), cx))
    }

    pub(super) fn tool(&mut self, id: &str, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let header = self.tool_header(id, tool, None, true, cx);
        let mut block = div().flex().flex_col().typed(Type::Ui).child(header);
        if !open {
            if let Some(line) = &tool.line {
                let failed = tool.status == Status::Failed;
                block = block.child(
                    div()
                        .flex()
                        .gap(zpx(8.))
                        .pl(zpx(16.))
                        .font_family(fonts::mono().family)
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(div().text_color(t.ink_dim.opacity(0.5)).child("⎿"))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when(failed, |el| el.text_color(t.bad.opacity(0.9)))
                                .child(line.text.clone()),
                        )
                        .when(line.more > 0, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(t.ink_dim.opacity(0.6))
                                    .child(format!("… +{} lines", line.more)),
                            )
                        }),
                );
            }
            return block
                .children(self.tool_images(id, tool, cx))
                .into_any_element();
        }
        let mut body = div()
            .mt(zpx(4.))
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .border_l_1()
            .border_color(t.edge)
            .pl(zpx(12.));
        if !tool.input.is_empty() {
            body = body.child(self.pre(&format!("{id}#input"), 192., false, cx));
        }
        if let Some(skill) = &tool.skill_body {
            body = body.child(
                div()
                    .child(
                        div()
                            .mb(zpx(4.))
                            .typed(Type::Label)
                            .text_color(t.ink_dim.opacity(0.7))
                            .child("SKILL INSTRUCTIONS"),
                    )
                    .child(self.md(&format!("{id}#skill"), skill, cx)),
            );
        }
        if let Some(result) = &tool.result {
            body = body.child(self.output(&format!("{id}#result"), result, cx));
        }
        block
            .child(body)
            .children(self.tool_images(id, tool, cx))
            .into_any_element()
    }

    pub(super) fn sent(&mut self, id: &str, sent: &Sent, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let why = sent.delivery.why();
        let header = step(&format!("{id}#toggle"), cx)
            .on_click(self.toggler(id.to_string(), cx))
            .text_color(t.ink_dim)
            .child(if sent.delivery.running() {
                spinner(Size::Xs, t.ink_dim).into_any_element()
            } else {
                icon(Key::Agents, Size::Xs).into_any_element()
            })
            .child(
                div()
                    .max_w(relative(0.6))
                    .flex_shrink_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(sent.label.clone()),
            )
            .when_some(sent.delivery.words(), |el, words| {
                let words = format!("· {words}");
                let (line, bad) = match why {
                    Some(why) => (format!("{words}  · {why}"), Some(0..words.len())),
                    None => (words, None),
                };
                el.child(
                    div().min_w_0().truncate().child(
                        StyledText::new(line)
                            .with_highlights(bad.map(|range| (range, t.bad_ink.into()))),
                    ),
                )
            })
            .child(chevron(open, None, cx));
        let body = open.then(|| {
            div()
                .mt(zpx(4.))
                .flex()
                .flex_col()
                .gap(zpx(8.))
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(12.))
                .child(self.report(&format!("{id}#text"), &sent.text, cx))
                .children(
                    (sent.result.as_ref())
                        .map(|result| self.output(&format!("{id}#result"), result, cx)),
                )
        });
        div()
            .flex()
            .flex_col()
            .typed(Type::Ui)
            .child(header)
            .children(body)
            .into_any_element()
    }

    fn tool_images(&mut self, id: &str, tool: &Tool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picture = self.images.of_tool(tool)?;
        self.image_cards(id, vec![picture], true, true, None, cx)
    }

    /// `ToolResultOutput`.
    fn output(&self, key: &str, result: &ToolResult, cx: &App) -> AnyElement {
        self.pre(key, 384., result.is_error, cx)
    }

    pub(super) fn group(&mut self, id: &str, body: &Body, cx: &mut Context<Self>) -> AnyElement {
        let Body::Group {
            label,
            explored,
            running,
            failed,
            asking,
            members,
        } = body
        else {
            return div().into_any_element();
        };
        let (explored, running, failed) = (*explored, *running, *failed);
        let t = tokens(cx);
        let open = *asking || self.open.contains(id);
        let header = step(&format!("{id}#toggle"), cx)
            .on_click(self.toggler(id.to_string(), cx))
            .text_color(t.ink_dim)
            .child(if running {
                spinner(Size::Xs, t.ink_dim).into_any_element()
            } else {
                icon(Key::Tool, Size::Xs).into_any_element()
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(!explored, |el| {
                        el.font_weight(gpui::FontWeight::MEDIUM).text_color(t.ink)
                    })
                    .child(label.to_string()),
            )
            .when(running && !explored, |el| el.child("· working…"))
            .when(failed > 0, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(zpx(4.))
                        .text_color(t.bad.opacity(0.9))
                        .child(icon(Key::Failed, Size::Xs))
                        .child(format!("{failed} failed")),
                )
            })
            .child(chevron(open, None, cx));
        let mut block = div().flex().flex_col().typed(Type::Ui).child(header);
        if open {
            let mut list = div()
                .mt(zpx(4.))
                .flex()
                .flex_col()
                .gap(zpx(4.))
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(12.));
            for member in members {
                list = list.child(self.row(member, cx));
            }
            block = block.child(list);
        } else {
            let images: Vec<Picture> = members
                .iter()
                .filter_map(|member| match &member.body {
                    Body::Tool(tool) => self.images.of_tool(tool),
                    _ => None,
                })
                .collect();
            block = block.children(self.image_cards(id, images, true, true, None, cx));
        }
        block.into_any_element()
    }

    pub(super) fn agent_line(
        &mut self,
        id: &str,
        left: &Left,
        tool: &Tool,
        children: &[Row],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let key = format!("{id}#toggle");
        let header = step(&key, cx)
            .on_click(self.toggler(id.to_string(), cx))
            .child(status_dot(tool.status, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .gap(zpx(4.))
                    .text_color(t.ink_dim)
                    .child(div().min_w_0().truncate().child(left.name.clone()))
                    .child(tracked_with(
                        || format!("{id}#outcome"),
                        div()
                            .relative()
                            .flex_shrink_0()
                            .child(format!("· {}", left.outcome)),
                    )),
            )
            .child(chevron(open, None, cx));
        let mut block = div()
            .flex()
            .flex_col()
            .typed(Type::Ui)
            .child(tracked(key.clone(), header.relative()));
        if open {
            block = block.child(self.run_body(id, tool, children, cx));
        }
        block.into_any_element()
    }

    pub(super) fn subagent(
        &mut self,
        id: &str,
        tool: &Tool,
        tools: usize,
        running: bool,
        children: &[Row],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.open.contains(id);
        let extra = (tools > 0).then(|| {
            format!(
                "{tools} tool{}{}",
                if tools == 1 { "" } else { "s" },
                if running { " · working…" } else { "" }
            )
        });
        let header = self.tool_header(id, tool, extra, false, cx);
        let mut block = div().flex().flex_col().typed(Type::Ui).child(header);
        if open {
            block = block.child(self.run_body(id, tool, children, cx));
        }
        block.into_any_element()
    }

    /// A subagent's calls, then its result.
    fn run_body(
        &mut self,
        id: &str,
        tool: &Tool,
        children: &[Row],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let t = tokens(cx);
        // `space-y-2` between the list and the result; the list keeps its per-kind gaps.
        let list = children.iter().enumerate().fold(div(), |list, (i, child)| {
            let above = gap(i.checked_sub(1).map(|p| &children[p]), child);
            list.child(div().mt(zpx(above)).child(self.row(child, cx)))
        });
        let mut body = div()
            .mt(zpx(4.))
            .flex()
            .flex_col()
            .gap(zpx(8.))
            .border_l_1()
            .border_color(t.edge)
            .pl(zpx(12.))
            .child(list);
        if let Some(result) = &tool.result {
            body = body.child(
                div()
                    .child(
                        div()
                            .mb(zpx(4.))
                            .typed(Type::Label)
                            .text_color(t.ink_dim.opacity(0.7))
                            .child("RESULT"),
                    )
                    .child(self.output(&format!("{id}#result"), result, cx)),
            );
        }
        body
    }

    pub(super) fn plan(&mut self, plan: &Plan, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let card_id = format!("plan:{}", plan.tool_use_id);
        let meta = self.plan_meta(plan);
        let title = self.plan_title(plan);
        let hint = format!("{card_id}:hint");
        let active = self.previewing.as_deref() == Some(plan.tool_use_id.as_str());
        let wide = self.plan_wide.clone();
        let fits = wide
            .borrow()
            .get(&plan.tool_use_id)
            .copied()
            .unwrap_or(false);
        let measured = plan.tool_use_id.clone();
        let view = cx.entity_id();
        let clicked = plan.clone();
        tracked(
            card_id.clone(),
            div()
                .id(SharedString::from(card_id))
                .relative()
                .w_full()
                .max_w(zpx(420.))
                .flex()
                .items_center()
                .gap(zpx(10.))
                .rounded(zpx(5.))
                .border_1()
                .bg(t.panel)
                .px(zpx(13.))
                .py(zpx(11.))
                .cursor_pointer()
                .map(|el| match active {
                    // `shadow-ring-active`: a 3px ring of ink at 13.3%.
                    true => el.border_color(t.ink).shadow(vec![gpui::BoxShadow {
                        color: t.ink.opacity(0.133),
                        offset: gpui::point(gpui::px(0.), gpui::px(0.)),
                        blur_radius: gpui::px(0.),
                        spread_radius: gpui::px(3.),
                        inset: false,
                    }]),
                    false => el.border_color(t.edge).hover(move |s| s.bg(t.panel_2)),
                })
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(TranscriptEvent::Preview(clicked.clone()))
                }))
                // `@[340px]` measures the content box: the padding box less 13px each side.
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let rem = window.rem_size();
                            let content = bounds.size.width - zpx(26.).to_pixels(rem);
                            let fits = content >= zpx(340.).to_pixels(rem);
                            // A refresh mid-draw is dropped: notify once the frame is done.
                            if wide.borrow_mut().insert(measured.clone(), fits) != Some(fits) {
                                cx.defer(move |cx| cx.notify(view));
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(icon(PLAN_ICON, Size::Md).text_color(t.ink_dim))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .typed(Type::Body)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child(title),
                        )
                        .child(
                            div()
                                .truncate()
                                .typed(Type::Meta)
                                .tabular()
                                .text_color(t.ink_4)
                                .child(meta),
                        ),
                )
                .when(!active && fits, |el| {
                    el.child(tracked(
                        hint,
                        div()
                            .relative()
                            .flex_shrink_0()
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .child("click to preview →"),
                    ))
                }),
        )
        .into_any_element()
    }

    pub(super) fn permission(&mut self, p: &Permission, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        match p.ask {
            Ask::Expired | Ask::Denied => {
                let tail = if p.ask == Ask::Expired {
                    "· expired"
                } else {
                    "· denied"
                };
                return div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(icon(Key::Permissions, Size::Xs))
                    .child(
                        div()
                            .font_family(fonts::mono().family)
                            .text_color(t.ink)
                            .child(p.label.clone()),
                    )
                    .when(p.ask == Ask::Expired && !p.summary.is_empty(), |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::mono().family)
                                .child(p.summary.clone()),
                        )
                    })
                    .child(tail)
                    .into_any_element();
            }
            Ask::Open => {}
        }
        let rid = p.request_id.clone();
        let button = |suffix: &str| format!("permission:{rid}:{suffix}");
        let model = self.model.clone();
        let (allow, session, deny) = (model.clone(), model.clone(), model);
        let (r1, r2, r3, tool) = (rid.clone(), rid.clone(), rid.clone(), p.tool_name.clone());
        let detail = match &p.file {
            Some(file) => file_chip(file, cx).into_any_element(),
            None => div()
                .min_w_0()
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child(p.summary.clone())
                .into_any_element(),
        };
        let ring = t.accent;
        let shown = self.asked.as_ref() == Some(&p.request_id);
        let held = shown && self.ask_held;
        q_card(cx)
            .when(shown, |el| {
                el.track_focus(&self.ask_focus)
                    .focus(move |s| s.border_color(ring))
            })
            .child(card_title(Key::Permissions, "Permission required", cx))
            .child(
                div()
                    .mt(zpx(8.))
                    .flex()
                    .items_center()
                    .gap(zpx(6.))
                    .rounded(zpx(3.))
                    .border_1()
                    .border_color(t.warn.opacity(0.2))
                    .bg(t.surface.opacity(0.4))
                    .px(zpx(10.))
                    .py(zpx(8.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .typed(Type::Meta)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(p.label.clone()),
                    )
                    .child(detail),
            )
            .child(
                div()
                    .mt(zpx(10.))
                    .flex()
                    .flex_wrap()
                    .gap(zpx(8.))
                    .child(tracked(
                        button("allow"),
                        web_button(button("allow"), "Allow once", Look::Accent, Scale::Md, cx)
                            .when(!held, |b| b.no_tab_stop())
                            .on_click(move |_, _, cx| {
                                allow.update(cx, |m, cx| m.respond_permission(&r1, true, None, cx))
                            }),
                    ))
                    .when(!p.always_ask, |el| {
                        el.child(tracked(
                            button("session"),
                            web_button(
                                button("session"),
                                "Allow for this agent",
                                Look::Ghost,
                                Scale::Md,
                                cx,
                            )
                            .on_click(move |_, _, cx| {
                                session.update(cx, |m, cx| m.allow_for_session(&r2, &tool, cx))
                            }),
                        ))
                    })
                    .child(tracked(
                        button("deny"),
                        web_button(button("deny"), "Deny", Look::Danger, Scale::Md, cx).on_click(
                            move |_, _, cx| {
                                deny.update(cx, |m, cx| m.respond_permission(&r3, false, None, cx))
                            },
                        ),
                    )),
            )
            .into_any_element()
    }

    /// `AuthPromptCard`.
    pub(super) fn auth_card(&self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let model = self.model.read(cx);
        let title = match model.sign_in_at(cx) {
            SignInAt::Lead => lead_sign_in::TITLE.to_string(),
            SignInAt::Harness | SignInAt::Unknown => {
                let label = (model.entry()).map_or("The agent", |e| harness_label(e.harness));
                format!("{label} couldn't sign in")
            }
        };
        tracked_with(
            || format!("auth:{id}"),
            q_card(cx)
                .relative()
                .child(card_title(Key::Lock, &title, cx))
                .child(self.auth_actions(id, false, cx)),
        )
        .into_any_element()
    }

    /// `AuthActions`.
    pub(super) fn auth_actions(
        &self,
        id: &str,
        retry_first: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let retry = format!("auth:{id}:retry");
        let settings = format!("auth:{id}:settings");
        let model = self.model.clone();
        let harness = model.read(cx).entry().and_then(|e| e.harness);
        let retrying = self.retrying(cx);
        let (settings_look, retry_look) = match retry_first {
            true => (Look::Ghost, Look::Accent),
            false => (Look::Accent, Look::Ghost),
        };
        let settings = match model.read(cx).sign_in_at(cx) {
            SignInAt::Lead => {
                let (connection, io) = model.read(cx).link();
                let id = format!("auth:{id}:sign-in");
                lead_sign_in::button(id, settings_look, retrying, &connection, &io, cx)
            }
            SignInAt::Harness | SignInAt::Unknown => {
                let label = match harness {
                    Some(harness) => {
                        format!("Open {} settings", crate::format::harness_name(harness))
                    }
                    None => "Open agent settings".to_string(),
                };
                tracked(
                    settings.clone(),
                    web_button_state(
                        settings,
                        label,
                        settings_look,
                        Scale::Md,
                        false,
                        retrying,
                        cx,
                    )
                    .when(!retrying, |el| {
                        el.on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(TranscriptEvent::OpenSettings(harness))
                        }))
                    }),
                )
                .into_any_element()
            }
        };
        let retry = tracked(
            retry.clone(),
            web_button_state(retry, "Retry", retry_look, Scale::Md, retrying, false, cx)
                .when(!retrying, |el| {
                    el.on_click(move |_, _, cx| model.update(cx, |m, cx| m.retry_auth(cx)))
                }),
        )
        .into_any_element();
        let [first, second] = match retry_first {
            true => [retry, settings],
            false => [settings, retry],
        };
        div()
            .relative()
            .mt(zpx(10.))
            .flex()
            .flex_wrap()
            .gap(zpx(8.))
            .child(first)
            .child(second)
    }

    /// `ProtocolErrorBlock`.
    pub(super) fn error(&mut self, id: &str, detail: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let body = open
            .then(|| self.store.get(&format!("{id}#raw")))
            .flatten()
            .map(|state| {
                div()
                    .id(SharedString::from(format!("{id}#raw")))
                    .border_t_1()
                    .border_color(t.edge)
                    .max_h(zpx(192.))
                    .overflow_y_scroll()
                    .px(zpx(12.))
                    .py(zpx(8.))
                    .text_color(t.ink_dim)
                    .child(
                        markdown::view(state, cx)
                            .typed(Type::Meta)
                            .font_family(fonts::mono().family),
                    )
            });
        div()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(zpx(6.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .child(
                div()
                    .id(SharedString::from(format!("{id}#toggle")))
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .px(zpx(12.))
                    .py(zpx(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.4)))
                    .on_click(self.toggler(id.to_string(), cx))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(zpx(4.))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(
                                div()
                                    .flex_none()
                                    .child(icon(Key::Warning, Size::Xs).text_color(t.warn)),
                            )
                            .child(div().min_w_0().child(detail.to_string())),
                    )
                    .child(chevron(open, None, cx)),
            )
            .when_some(body, |el, body| el.child(body))
            .into_any_element()
    }

    /// `CompactDivider`.
    pub(super) fn compact(
        &mut self,
        id: &str,
        label: &str,
        summary: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let label = label.to_uppercase();
        let middle = match summary {
            Some(_) => div()
                .id(SharedString::from(format!("{id}#toggle")))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(zpx(4.))
                .rounded(zpx(4.))
                .px(zpx(4.))
                .py(zpx(2.))
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .on_click(self.toggler(id.to_string(), cx))
                .child(label)
                .child(chevron(open, None, cx))
                .into_any_element(),
            None => div().flex_shrink_0().child(label).into_any_element(),
        };
        let body = summary
            .filter(|_| open)
            .and_then(|_| self.store.get(&format!("{id}#summary")))
            .map(|state| {
                div()
                    .id(SharedString::from(format!("{id}#summary")))
                    .mt(zpx(8.))
                    .max_h(zpx(384.))
                    .overflow_y_scroll()
                    .rounded(zpx(6.))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .p(zpx(12.))
                    .text_color(t.ink_dim)
                    .child(markdown::view(state, cx))
            });
        div()
            .flex()
            .flex_col()
            .typed(Type::Label)
            .text_color(t.ink_dim.opacity(0.7))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .child(rule(t.edge))
                    .child(middle)
                    .child(rule(t.edge)),
            )
            .when_some(body, |el, b| el.child(b))
            .into_any_element()
    }

    /// `ExitNotice`: stderr shows only when there is no remedy.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn exit(
        &mut self,
        id: &str,
        label: &str,
        bad: bool,
        remedy: Option<&str>,
        stderr: Option<&str>,
        auth: Option<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let stderr = stderr
            .filter(|_| bad && remedy.is_none())
            .map(|_| self.pre(&format!("{id}#stderr"), 160., false, cx));
        notice(label, bad, cx)
            .when_some(remedy, |el, remedy| {
                el.child(
                    div()
                        .mt(zpx(4.))
                        .text_center()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(remedy.to_string()),
                )
            })
            .when_some(stderr, |el, pre| el.child(div().mt(zpx(8.)).child(pre)))
            .when_some(auth, |el, auth| el.child(auth))
            .into_any_element()
    }

    pub(super) fn queued_chip(
        &mut self,
        index: usize,
        message: &QueuedMessage,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let ended = self.model.read(cx).entry().is_some_and(|e| {
            e.view.state == SessionState::Crashed
                || (e.view.state == SessionState::Killed && !e.handed_over)
        });
        let state = if message.client_message_id.is_none() && (message.undelivered || ended) {
            "Not delivered, waiting for you"
        } else {
            "Queued"
        };
        let cancel = self.can_withdraw || message.client_message_id.is_none();
        let model = self.model.clone();
        let cancel_id = format!("queued:{index}:cancel");
        let key = format!("queued#{index}");
        let body = if super::super::complete::has_helper_mentions(&message.text) {
            self.inline_chips_body(&key, None, &message.text, cx)
        } else {
            self.plain(&key, Type::Body, cx)
        };
        div()
            .flex()
            .flex_col()
            .items_end()
            .child(
                div()
                    .max_w(relative(0.85))
                    .min_w_0()
                    .rounded(zpx(8.))
                    .border_1()
                    .border_dashed()
                    .border_color(t.edge)
                    .bg(t.panel_2.opacity(0.6))
                    .opacity(0.6)
                    .px(zpx(14.))
                    .py(zpx(10.))
                    .child(body)
                    .when(!message.attachments.is_empty(), |el| {
                        el.child(attachments(
                            &message.attachments,
                            &[],
                            |_, chip| chip.into_any_element(),
                            cx,
                        ))
                    }),
            )
            .child(
                div()
                    .mt(zpx(4.))
                    .flex()
                    .items_center()
                    .gap(zpx(4.))
                    .typed(Type::UiSm)
                    .text_color(t.ink_dim)
                    .child(icon(Key::Queued, Size::Xs))
                    .child(tracked_with(
                        || format!("queued:{index}:state:{state}"),
                        div().relative().child(state),
                    ))
                    .when(cancel, |el| {
                        el.child(tracked(
                            cancel_id.clone(),
                            div()
                                .id(SharedString::from(cancel_id))
                                .relative()
                                .size(zpx(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(zpx(4.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(t.edge.opacity(0.6)))
                                .on_click(move |_, _, cx| {
                                    model.update(cx, |m, cx| m.cancel_queued(index, cx))
                                })
                                .child(icon(Key::Close, Size::Xs)),
                        ))
                    }),
            )
            .into_any_element()
    }
}
