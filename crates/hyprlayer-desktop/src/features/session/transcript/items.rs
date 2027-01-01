use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div, relative,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::session::transcript::{Attachment, AttachmentKind};
use hyprlayer_core::models::session::ExitOutcome;
use hyprlayer_models::{Goal, GoalCheckOutcome, GoalIteration};
use hyprlayer_ui::icon::{Key, Size, icon, stream_cursor};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use hyprlayer_ui::{fonts, markdown};

use super::super::complete::{self, HelperSegment};
use super::super::rows::{self, Body, Incoming, IncomingKind, IncomingLink, Row, StartedBy, User};
use super::image_cache::Picture;
use super::widgets::{
    attachments, boundary, chevron, notice, rule, show_goal_checks, step, step_static, strip_text,
};
use super::{Transcript, TranscriptEvent};
use crate::effects;
use crate::features::goals::aside::check_ticks;
use crate::features::goals::display::iteration_spend;
use crate::features::goals::session_goal::SessionGoal;
use crate::format::{elapsed, relative_time};

impl Transcript {
    pub(super) fn md(&self, key: &str, text: &str, cx: &App) -> AnyElement {
        let Some(state) = self.store.get(key) else {
            return div().into_any_element();
        };
        // A column, so the view's pull-up shortens the row instead of collapsing through it.
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(markdown::view(state, cx).mt(-markdown::lead(text)))
            .into_any_element()
    }

    /// An agent's report or a notice: Markdown at the bubble's size, its line breaks kept.
    pub(super) fn report(&self, key: &str, text: &str, cx: &App) -> AnyElement {
        let Some(state) = self.store.get(key) else {
            return div().into_any_element();
        };
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(markdown::view_typed(state, Type::Body, cx).mt(-markdown::lead(text)))
            .into_any_element()
    }

    pub(super) fn plain(&self, key: &str, ty: Type, cx: &App) -> AnyElement {
        let Some(state) = self.store.get(key) else {
            return div().into_any_element();
        };
        div()
            .w_full()
            .min_w_0()
            .child(markdown::view(state, cx).typed(ty))
            .into_any_element()
    }

    pub(super) fn inline_chips_body(
        &self,
        owner_id: &str,
        leading_chip: Option<(&str, &str)>,
        text: &str,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let mut chip_index = 0usize;
        let mut lines = Vec::new();
        for (line_idx, line) in text.split('\n').enumerate() {
            let line_leading = (line_idx == 0).then_some(leading_chip).flatten();
            if line.is_empty() && line_leading.is_none() {
                lines.push(div().h(zpx(16.)).into_any_element());
                continue;
            }
            enum Piece<'a> {
                Word(&'a str),
                LeadingChip(&'a str, &'a str),
                HelperChip(&'a str),
            }
            let mut pieces: Vec<(Piece<'_>, bool)> = Vec::new();
            if let Some((tracker, name)) = line_leading {
                pieces.push((Piece::LeadingChip(tracker, name), !line.is_empty()));
            }
            for seg in complete::parse_helper_mentions(line) {
                match seg {
                    HelperSegment::Text(chunk) => {
                        if chunk.chars().next().is_some_and(char::is_whitespace)
                            && let Some((_, space_after)) = pieces.last_mut()
                        {
                            *space_after = true;
                        }
                        let trailing_ws = chunk.chars().last().is_some_and(char::is_whitespace);
                        let mut words = chunk.split_whitespace().peekable();
                        while let Some(word) = words.next() {
                            let space_after = words.peek().is_some() || trailing_ws;
                            pieces.push((Piece::Word(word), space_after));
                        }
                    }
                    HelperSegment::Agent { name, .. } => {
                        pieces.push((Piece::HelperChip(name), false));
                    }
                }
            }
            if let Some((_, space_after)) = pieces.last_mut() {
                *space_after = false;
            }
            let mut row = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_y(zpx(2.))
                .typed(Type::Body)
                .text_color(t.ink);
            for (piece, space_after) in pieces {
                let child = match piece {
                    Piece::Word(word) => div()
                        .max_w_full()
                        .when(space_after, |el| el.mr(zpx(4.)))
                        .child(word.to_string())
                        .into_any_element(),
                    Piece::LeadingChip(tracker, name) => div()
                        .max_w_full()
                        .when(space_after, |el| el.mr(zpx(4.)))
                        .child(agent_chip_el(tracker.to_string(), name.to_string(), cx))
                        .into_any_element(),
                    Piece::HelperChip(name) => {
                        let tracker = format!("transcript:helper-chip:{owner_id}:{chip_index}");
                        chip_index += 1;
                        div()
                            .max_w_full()
                            .when(space_after, |el| el.mr(zpx(4.)))
                            .child(agent_chip_el(tracker, name.to_string(), cx))
                            .into_any_element()
                    }
                };
                row = row.child(child);
            }
            lines.push(row.into_any_element());
        }
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(zpx(2.))
            .children(lines)
            .into_any_element()
    }

    /// `<pre>` boxes: tool input and output, stderr, raw errors.
    pub(super) fn pre(&self, key: &str, max_h: f32, bad: bool, cx: &App) -> AnyElement {
        let Some(state) = self.store.get(key) else {
            return div().into_any_element();
        };
        let t = tokens(cx);
        let (bg, ink) = if bad {
            (t.bad.opacity(0.1), t.bad)
        } else {
            (t.surface.opacity(0.6), t.ink_dim)
        };
        div()
            .id(SharedString::from(format!("{key}#pre")))
            .max_h(zpx(max_h))
            .overflow_y_scroll()
            .rounded(zpx(4.))
            .bg(bg)
            .p(zpx(8.))
            .font_family(fonts::mono().family)
            .text_color(ink)
            .child(
                markdown::view(state, cx)
                    .typed(Type::Meta)
                    .font_family(fonts::mono().family),
            )
            .into_any_element()
    }

    /// The kind-to-renderer table.
    pub(super) fn row(&mut self, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let id = row.id.as_str();
        match &row.body {
            Body::User(user) => self.user(id, user, cx),
            Body::GoalIteration {
                client_message_id, ..
            } => self.goal_iteration(id, client_message_id.as_deref(), cx),
            Body::Assistant {
                text,
                streaming,
                auth_prompt,
            } => {
                let text = self.assistant(id, text, *streaming, cx);
                if !auth_prompt || !self.model.read(cx).draws_sign_in_card(cx) {
                    return text;
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(12.))
                    .child(text)
                    .child(self.auth_card(id, cx))
                    .into_any_element()
            }
            Body::Thinking { .. } => self.thinking(id, cx),
            Body::Skill { name, body, .. } => self.skill(id, name, body.as_deref(), cx),
            Body::Tool(tool) => self.tool(id, tool, cx),
            Body::Group { .. } => self.group(id, &row.body, cx),
            Body::Subagent {
                tool,
                tools,
                running,
                children,
            } => self.subagent(id, tool, *tools, *running, children, cx),
            Body::Agent {
                left,
                tool,
                children,
            } => self.agent_line(id, left, tool, children, cx),
            Body::Plan(plan) => self.plan(plan, cx),
            Body::Permission(permission) => self.permission(permission, cx),
            Body::Error { detail, .. } => self.error(id, detail, cx),
            Body::Compact { label, summary } => self.compact(id, label, summary.as_deref(), cx),
            Body::Divider { label } => {
                let t = tokens(cx);
                boundary(label, t.ink_dim.opacity(0.7), t.edge, cx)
            }
            Body::Sent(sent) => self.sent(id, sent, cx),
            Body::Started { by, label, detail } => {
                let glyph = match by {
                    StartedBy::Wakeup => Key::Wake,
                    StartedBy::Task => Key::Tasks,
                };
                let t = tokens(cx);
                step_static(cx)
                    .typed(Type::Ui)
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(zpx(8.))
                            .rounded_full()
                            .bg(t.accent),
                    )
                    .child(icon(glyph, Size::Xs).text_color(t.ink_dim))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(fonts::mono().family)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(label.clone()),
                    )
                    .when_some(detail.clone(), |el, d| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::mono().family)
                                .text_color(t.ink_dim)
                                .child(d),
                        )
                    })
                    .into_any_element()
            }
            Body::NativeContinuation { lead, reason } => {
                let t = tokens(cx);
                step_static(cx)
                    .typed(Type::Ui)
                    .child(icon(Key::Repeat, Size::Xs).text_color(t.ink_dim))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(lead.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(t.ink_dim)
                            .child(reason.clone()),
                    )
                    .into_any_element()
            }
            Body::Exit {
                label,
                bad,
                remedy,
                stderr,
                auth_prompt,
                cut_off,
            } => {
                let auth =
                    (*auth_prompt && self.model.read(cx).draws_sign_in_card(cx)).then(|| {
                        div().flex().justify_center().child(tracked_with(
                            || format!("auth:{id}"),
                            self.auth_actions(id, *cut_off, cx),
                        ))
                    });
                self.exit(
                    id,
                    label,
                    *bad,
                    remedy.as_deref(),
                    stderr.as_deref(),
                    auth,
                    cx,
                )
            }
            Body::Interrupted => {
                notice(rows::exit_label(ExitOutcome::Interrupted), false, cx).into_any_element()
            }
        }
    }

    fn user(&mut self, id: &str, user: &User, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let mut bubble = div()
            .max_w(relative(super::images::BUBBLE_SHARE))
            .min_w_0()
            .flex()
            .flex_col()
            .items_start()
            .rounded(zpx(8.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .px(zpx(14.))
            .py(zpx(10.));
        let created_at = self.sent_at.get(id).copied();
        if let Some(device) = &user.from {
            let when = created_at
                .map(|at| format!(" · {}", relative_time(at)))
                .unwrap_or_default();
            bubble = bubble.child(
                div()
                    .mb(zpx(4.))
                    .flex()
                    .items_center()
                    .gap(zpx(4.))
                    .rounded(zpx(3.))
                    .bg(t.info.opacity(0.1))
                    .px(zpx(6.))
                    .py(zpx(2.))
                    .typed(Type::Tag)
                    .text_color(t.info)
                    .child(icon(Key::Device, Size::Xs))
                    .child(format!("from {device}{when}")),
            );
        }
        if let Some(stage) = &user.stage {
            bubble = bubble.child(
                div()
                    .mb(zpx(4.))
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(stage.to_uppercase()),
            );
        }
        let leading_agent = self
            .agent_name
            .as_ref()
            .filter(|_| self.built.first_agent_message_id.as_deref() == Some(id))
            .cloned();
        if !user.text.is_empty() {
            let plain_body = user.incoming.is_none() && user.prompt.is_none();
            if plain_body && (leading_agent.is_some() || complete::has_helper_mentions(&user.text))
            {
                let leading = leading_agent
                    .as_deref()
                    .map(|name| ("transcript:agent-chip", name));
                let body = self.inline_chips_body(id, leading, &user.text, cx);
                bubble = bubble.child(div().w_full().child(body));
            } else {
                let body = if let Some(incoming) = &user.incoming {
                    self.incoming(id, incoming, cx)
                } else if let (Some(review), Some(_)) = (&user.review, &user.prompt) {
                    self.review(id, review, cx)
                } else if let Some(name) = &user.prompt {
                    self.prompt_card(id, name, &user.text, cx)
                } else {
                    self.plain(id, Type::Body, cx)
                };
                if let Some(name) = leading_agent {
                    let chip = agent_chip_el("transcript:agent-chip".into(), name, cx);
                    bubble = bubble
                        .child(div().mb(zpx(4.)).child(chip))
                        .child(div().w_full().child(body));
                } else {
                    bubble = bubble.child(div().w_full().child(body));
                }
            }
        } else if let Some(name) = leading_agent {
            let chip = agent_chip_el("transcript:agent-chip".into(), name, cx);
            bubble = bubble.child(chip);
        }
        let (images, files): (Vec<&Attachment>, Vec<&Attachment>) = user
            .attachments
            .iter()
            .partition(|a| a.kind == AttachmentKind::Image);
        if !files.is_empty() {
            let files: Vec<Attachment> = files.into_iter().cloned().collect();
            bubble = bubble.child(
                div()
                    .when(!user.text.is_empty(), |el| el.mt(zpx(8.)))
                    .child(attachments(
                        &files,
                        &[],
                        |_, chip| chip.into_any_element(),
                        cx,
                    )),
            );
        }
        let shown = images
            .into_iter()
            .map(|a| Picture::file(&a.path))
            .chain(super::images::in_text(&user.text))
            .collect();
        let fit_within = self.images.bubble_fit();
        let cards = self.image_cards(id, shown, false, true, fit_within, cx);
        let measure = cards
            .is_some()
            .then(|| self.images.row_measure(cx.weak_entity()));
        if let Some(cards) = cards {
            bubble = bubble.child(div().w_full().child(cards));
        }
        let group = SharedString::from(format!("user:{id}"));
        // The bubble shrinks to its text as a row item: GPUI's layout settles a row item's width
        // before its height, while a shrink-to-fit column item keeps a height measured wider than
        // it paints (a Markdown list with inline code then spills out below it).
        let row = div()
            .relative()
            .flex()
            .justify_end()
            .child(bubble)
            .children(measure);
        div()
            .group(group.clone())
            .flex()
            .flex_col()
            .child(row)
            .child(self.user_toolbar(id, user, created_at, group, cx))
            .into_any_element()
    }

    /// `IncomingMessageCard`: the sender's kind, title and links over the body.
    fn incoming(&mut self, id: &str, incoming: &Incoming, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let glyph = match incoming.kind {
            IncomingKind::Wake => Key::Wake,
            IncomingKind::Agent => Key::Agents,
            IncomingKind::Hyprlayer => Key::Server,
        };
        let ids = incoming.ids.join("\n");
        let title = div()
            .id(SharedString::from(format!("{id}#sender")))
            .min_w_0()
            .flex()
            .items_center()
            .gap(zpx(6.))
            .when(!ids.is_empty(), |el| {
                el.tooltip(move |window, cx| Tooltip::new(ids.clone()).build(window, cx))
            })
            .child(icon(glyph, Size::Xs).flex_shrink_0().text_color(t.ink_dim))
            .child(
                div()
                    .truncate()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(incoming.title.clone()),
            );
        let links = incoming.links.iter().enumerate().map(|(i, link)| {
            let tracker = format!("row:{id}:link:{i}");
            let (glyph, tip) = match link {
                IncomingLink::Pr { url, .. } => (Key::External, url.clone()),
                IncomingLink::Agent { id, .. } => (Key::ArrowRight, id.clone()),
            };
            let (label, link) = (link.label().to_string(), link.clone());
            tracked(
                tracker.clone(),
                div()
                    .id(SharedString::from(tracker))
                    .relative()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(zpx(2.))
                    .rounded(zpx(3.))
                    .text_color(t.info)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| match &link {
                        IncomingLink::Pr { url, .. } => effects::open_link(url.clone(), cx),
                        IncomingLink::Agent { id, .. } => {
                            cx.emit(TranscriptEvent::OpenSender(id.clone()))
                        }
                    }))
                    .child(label)
                    .child(icon(glyph, Size::Xs)),
            )
        });
        let links: Vec<_> = links.collect();
        div()
            .flex()
            .flex_col()
            .gap(zpx(4.))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(zpx(6.))
                    .typed(Type::UiSm)
                    .child(title)
                    .children(links),
            )
            .when(!incoming.body.is_empty(), |el| {
                el.child(self.report(id, &incoming.body, cx))
            })
            .into_any_element()
    }

    /// `UserMessageToolbar`: copy and rewind show on the message's hover; its time always shows.
    fn user_toolbar(
        &self,
        id: &str,
        user: &User,
        created_at: Option<f64>,
        group: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let text = user.text.as_str();
        let button = |suffix: &str, key: Key, tip: &'static str| {
            let tracker = format!("row:{id}:{suffix}");
            let hover = group.clone();
            tracked(
                tracker.clone(),
                div()
                    .id(SharedString::from(tracker))
                    .relative()
                    .size(zpx(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(4.))
                    .cursor_pointer()
                    .opacity(0.)
                    .group_hover(hover, |s| s.opacity(1.))
                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    .child(icon(key, Size::Xs)),
            )
        };
        let copy_tip = match &self.copied {
            Some((copied, _)) if copied == id => "Copied",
            _ => "Copy prompt",
        };
        let (copied, owner) = (text.to_string(), id.to_string());
        let (model, item, prompt) = (self.model.clone(), id.to_string(), text.to_string());
        div()
            .mt(zpx(4.))
            .flex()
            .items_center()
            .justify_end()
            .gap(zpx(4.))
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .child(button("copy", Key::Copy, copy_tip).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    if !copied.is_empty() {
                        this.copy(&owner, &copied, cx)
                    }
                },
            )))
            .when(user.can_rewind, |el| {
                el.child(button("rewind", Key::Rewind, "Rewind to here").on_click(
                    move |_, _, cx| model.update(cx, |m, cx| m.rewind(&item, &prompt, cx)),
                ))
            })
            .when_some(created_at, |el, at| {
                let tracker = format!("row:{id}:time");
                el.child(tracked(
                    tracker,
                    div().relative().ml(zpx(4.)).child(relative_time(at)),
                ))
            })
    }

    /// `PromptCard`.
    fn prompt_card(
        &mut self,
        id: &str,
        name: &str,
        body: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let key = format!("{id}#prompt");
        let open = self.open.contains(&key);
        let lines = body.split('\n').count();
        let header = step(&key, cx)
            .on_click(self.toggler(key.clone(), cx))
            .child(icon(Key::Prompt, Size::Xs).text_color(t.accent))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(name.to_string()),
            )
            .child(div().flex_shrink_0().text_color(t.ink_dim).child(format!(
                "{lines} {}",
                if lines == 1 { "line" } else { "lines" }
            )))
            .child(chevron(open, None, cx));
        let expanded = open.then(|| {
            div()
                .mt(zpx(4.))
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(12.))
                .child(self.plain(&format!("{id}#body"), Type::Body, cx))
        });
        div()
            .flex()
            .flex_col()
            .typed(Type::Ui)
            .child(header)
            .when_some(expanded, |el, body| el.child(body))
            .into_any_element()
    }

    fn review(&mut self, id: &str, review: &rows::Review, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let comments = if review.count == 1 {
            "comment"
        } else {
            "comments"
        };
        let mut card = div().flex().flex_col().gap(zpx(8.)).typed(Type::Ui).child(
            div()
                .flex()
                .items_center()
                .gap(zpx(6.))
                .text_color(t.ink)
                .child(icon(Key::Review, Size::Xs).text_color(t.accent))
                .child(format!(
                    "Review · Changes requested · {} / {} viewed · {} {comments}",
                    review.viewed, review.files, review.count
                )),
        );
        if review.summary.is_some() {
            card = card.child(self.plain(&format!("{id}#summary"), Type::Body, cx));
        }
        let items = review.items.iter().map(|item| {
            div()
                .flex()
                .gap(zpx(8.))
                .h(zpx(24.))
                .items_center()
                .child(
                    div()
                        .font_family(fonts::mono().family)
                        .typed(Type::Meta)
                        .text_color(t.ink_2)
                        .child(format!("{}:{}", item.path, item.line)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink)
                        .child(item.body.lines().next().unwrap_or_default().to_string()),
                )
        });
        card.child(
            div()
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(6.))
                .children(items),
        )
        .into_any_element()
    }

    pub fn goal_source(&self, cx: &App) -> Option<Entity<SessionGoal>> {
        self.goal.as_ref().map(|g| g.source(cx))
    }

    /// The session's newest goal and its iteration that sent `message`; an earlier goal's
    /// iteration isn't in the detail.
    fn iteration_of<'a>(
        &self,
        message: Option<&str>,
        cx: &'a App,
    ) -> Option<(&'a Goal, &'a GoalIteration)> {
        let source = self.goal_source(cx)?.read(cx);
        let goal = source.goal(cx)?;
        let message = message?;
        let it = (source.iterations(cx).iter()).find(|it| it.client_message_id == message)?;
        Some((goal, it))
    }

    /// "Iteration N of max · elapsed · spend", or "Goal iteration" for one the detail lacks.
    pub(super) fn iteration_label(&self, message: Option<&str>, cx: &App) -> String {
        let Some((goal, it)) = self.iteration_of(message, cx) else {
            return "Goal iteration".into();
        };
        let done = it.ended_at.map(|end| {
            [
                Some(elapsed(end - it.started_at)),
                iteration_spend(goal, it),
            ]
        });
        [Some(format!(
            "Iteration {} of {}",
            it.n, goal.limits.max_iterations
        ))]
        .into_iter()
        .chain(done.into_iter().flatten())
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// `closeIteration`: each checked iteration's strip and the row it sits above, `None` last.
    /// It closes at the next iteration, or at a message sent once its checks ran.
    pub(super) fn strips(&self, cx: &App) -> Vec<(Option<String>, GoalIteration)> {
        let Some(source) = self.goal_source(cx).map(|s| s.read(cx)) else {
            return Vec::new();
        };
        if source.goal(cx).is_none() {
            return Vec::new();
        }
        let iterations = source.iterations(cx);
        let ended = |message: &str| {
            (iterations.iter())
                .find(|it| it.client_message_id == message)
                .and_then(|it| it.ended_at)
        };
        let (mut closed, open) = self.built.rows.iter().fold(
            (Vec::new(), None::<&str>),
            |(mut closed, open), row| match (&row.body, open) {
                (
                    Body::GoalIteration {
                        client_message_id: Some(message),
                        ..
                    },
                    _,
                ) => {
                    closed.extend(open.map(|o| (Some(row.id.clone()), o)));
                    (closed, Some(message.as_str()))
                }
                (Body::User(_), Some(o))
                    if ended(o)
                        .zip(self.sent_at.get(&row.id))
                        .is_some_and(|(end, at)| *at >= end) =>
                {
                    closed.push((Some(row.id.clone()), o));
                    (closed, None)
                }
                _ => (closed, open),
            },
        );
        closed.extend(open.map(|o| (None, o)));
        closed
            .into_iter()
            .filter_map(|(before, message)| {
                let it = iterations
                    .iter()
                    .find(|it| it.client_message_id == message)?;
                (!it.results.is_empty()).then(|| (before, it.clone()))
            })
            .collect()
    }

    /// `GoalCheckStrip`: closes each finished iteration in one line; Details opens its checks.
    pub(super) fn strip(&self, it: &GoalIteration, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let failed = (it.results.iter())
            .filter(|r| r.outcome != GoalCheckOutcome::Pass)
            .count();
        let ms: f64 = it.results.iter().map(|r| f64::from(r.duration_ms)).sum();
        let tone = if failed > 0 { t.bad_ink } else { t.ok };
        let id = format!("goal-check-strip:{}", it.n);
        let details = format!("{id}:details");
        let (goal, n) = (it.goal_id.clone(), it.n);
        tracked(
            id.clone(),
            div()
                .relative()
                .ml(zpx(-6.))
                .mt(zpx(12.))
                .flex()
                .min_w_0()
                .items_center()
                .gap(zpx(10.))
                .rounded(zpx(4.))
                .px(zpx(6.))
                .py(zpx(4.))
                .typed(Type::Ui)
                .child(
                    icon(if failed > 0 { Key::Failed } else { Key::Check }, Size::Xs)
                        .flex_none()
                        .text_color(tone),
                )
                .child(
                    div()
                        .flex_none()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(format!("Checks · iteration {}", it.n)),
                )
                .child(check_ticks(&it.results, cx))
                .child(div().flex_none().text_color(tone).child(strip_text(it)))
                .when(ms >= 1000., |el| {
                    el.child(
                        div()
                            .flex_none()
                            .font_family(fonts::mono().family)
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(elapsed(ms)),
                    )
                })
                .child(tracked(
                    details.clone(),
                    div()
                        .id(SharedString::from(details))
                        .relative()
                        .ml_auto()
                        .h(zpx(24.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(zpx(4.))
                        .rounded(zpx(3.))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .px(zpx(8.))
                        .typed(Type::UiSm)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.ink_2)
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.edge.opacity(0.5)))
                        .on_click(move |_, _, cx| show_goal_checks(&goal, n, cx))
                        .child("Details")
                        .child(icon(Key::ChevronRight, Size::Xs)),
                )),
        )
        .into_any_element()
    }

    /// `GoalIterationDivider`: replaces the iteration's prompt bubble.
    fn goal_iteration(
        &mut self,
        id: &str,
        message: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = self.iteration_label(message, cx).to_uppercase();
        let key = format!("{id}#goal");
        let open = self.open.contains(&key);
        let t = tokens(cx);
        let prompt = open.then(|| {
            let state = self.store.get(id);
            div()
                .id(SharedString::from(format!("{id}#prompt")))
                .mt(zpx(8.))
                .max_h(zpx(384.))
                .overflow_y_scroll()
                .rounded(zpx(6.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .p(zpx(12.))
                .text_color(t.ink_dim)
                .when_some(state, |el, state| {
                    el.child(markdown::view(state, cx).typed(Type::Body))
                })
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
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(zpx(6.))
                            .child(icon(Key::Goal, Size::Xs))
                            .child(label),
                    )
                    .child(rule(t.edge))
                    .child(
                        div()
                            .id(SharedString::from(key.clone()))
                            .flex_shrink_0()
                            .rounded(zpx(4.))
                            .px(zpx(4.))
                            .py(zpx(2.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                            .on_click(self.toggler(key.clone(), cx))
                            // A button resets `text-transform`, so the label's capitals stop here.
                            .child(if open { "Hide prompt" } else { "Show prompt" }),
                    ),
            )
            .when_some(prompt, |el, p| el.child(p))
            .into_any_element()
    }

    fn assistant(
        &mut self,
        id: &str,
        text: &str,
        streaming: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        if !streaming {
            let body = self.md(id, text, cx);
            let images = super::images::in_text(text).collect();
            return match self.image_cards(id, images, false, false, None, cx) {
                Some(cards) => div()
                    .flex()
                    .flex_col()
                    .child(body)
                    .child(cards)
                    .into_any_element(),
                None => body,
            };
        }
        let body = match text.is_empty() {
            true => div()
                .typed(Type::BodyLg)
                .text_color(t.ink_dim)
                .child("…")
                .into_any_element(),
            false => self.md(id, text, cx),
        };
        div()
            .child(body)
            .child(
                div()
                    .ml(zpx(2.))
                    .pt(zpx(2.))
                    .child(stream_cursor(t.ink_dim)),
            )
            .into_any_element()
    }

    fn thinking(&self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let key = format!("{id}#toggle");
        div()
            .flex()
            .flex_col()
            .typed(Type::Ui)
            .child(
                step(&key, cx)
                    .on_click(self.toggler(id.to_string(), cx))
                    .text_color(t.ink_dim)
                    .child(div().w(zpx(8.)).flex_shrink_0().text_center().child("∴"))
                    .child(div().italic().child("Thinking"))
                    .child(chevron(open, Some(&key), cx)),
            )
            .when_some(
                open.then(|| self.store.get(&format!("{id}#text")))
                    .flatten(),
                |el, state| {
                    el.child(
                        div()
                            .mt(zpx(4.))
                            .border_l_1()
                            .border_color(t.edge)
                            .pl(zpx(12.))
                            .italic()
                            .text_color(t.ink_dim)
                            // `leading-prose`
                            .child(
                                markdown::view(state, cx)
                                    .typed(Type::Ui)
                                    .line_height(relative(1.65)),
                            ),
                    )
                },
            )
            .into_any_element()
    }

    /// `SkillChip`: a chip, not a step row; with instructions it toggles them.
    fn skill(
        &mut self,
        id: &str,
        name: &str,
        body: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.open.contains(id);
        let chip = div()
            .id(SharedString::from(format!("{id}#toggle")))
            .relative()
            .max_w_full()
            .flex()
            .items_center()
            .gap(zpx(6.))
            .rounded(zpx(3.))
            .bg(t.accent_soft)
            .px(zpx(10.))
            .py(zpx(4.))
            .typed(Type::Meta)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(t.ink_2)
            .child(icon(Key::Skill, Size::Xs))
            .child(div().truncate().child(format!("{name} · skill")))
            .when(body.is_some(), |el| {
                let tip = SharedString::from(format!("row:{id}:skill:tip"));
                el.cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .tooltip(move |window, cx| {
                        let tip = tip.clone();
                        Tooltip::element(move |_, _| {
                            tracked(
                                tip.clone(),
                                div().relative().child("Show skill instructions"),
                            )
                        })
                        .build(window, cx)
                    })
                    .on_click(self.toggler(id.to_string(), cx))
            });
        let expanded = body.filter(|_| open).map(|body| {
            div()
                .mt(zpx(4.))
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(12.))
                .child(self.md(&format!("{id}#skill"), body, cx))
        });
        div()
            .flex()
            .flex_col()
            .items_start()
            .typed(Type::Ui)
            .child(tracked_with(|| format!("row:{id}:skill"), chip))
            .when_some(expanded, |el, body| el.child(body))
            .into_any_element()
    }
}

fn agent_chip_el(tracker: String, name: String, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let tip_name = name.clone();
    tracked(
        tracker.clone(),
        div()
            .id(SharedString::from(tracker))
            .relative()
            .flex_shrink_0()
            .h(zpx(20.))
            .max_w(zpx(180.))
            .px(zpx(6.))
            .gap(zpx(4.))
            .rounded(zpx(4.))
            .bg(t.edge)
            .flex()
            .items_center()
            .typed(Type::Ui)
            .text_color(t.ink)
            .tooltip(hyprlayer_ui::track::tip(tip_name))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(t.ink_dim)
                    .child(icon(Key::Agents, Size::Xs)),
            )
            .child(div().min_w_0().truncate().child(name)),
    )
    .into_any_element()
}
