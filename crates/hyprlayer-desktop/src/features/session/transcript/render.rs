use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, relative,
};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::scroll::{Scrollbar, ScrollbarMode, ScrollbarThumbStyle};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;

use super::super::rows::Body;
use super::Transcript;
use super::scroll::{Follow, center, hold_place, latest_pill, read_past, redraw, turns_label};
use super::widgets::{boundary, gap, held_placeholder};

impl Render for Transcript {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let features = (self.connection.read(cx).client()).map(|client| client.server_features());
        self.images.begin_frame(
            window.scale_factor(),
            features.map(|features| features.tool_images),
        );
        let pane = cx.entity_id();
        super::image_cache::ImageCache::begin_frame(cx, pane);
        let t = tokens(cx);
        let older = self.built.start > 0;
        if let Some(follow) = self.follow() {
            let this = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = this.update(cx, |this, cx| match follow {
                    Follow::Page => this.page_down(cx),
                    Follow::Restuck => this.restuck(cx),
                });
            });
        }
        let held_below = self.built.hidden();
        let overflows = f32::from(self.scroll.max_offset().y) > 0.;
        let strips = self.strips(cx);
        self.ask_held = self.ask_focus.contains_focused(window, cx);
        let jump = self.jump.take();
        let mut jump_at = None;
        let mut divider_child = None;
        let rows = std::mem::take(&mut self.built.rows);
        let reading = !self.stuck;
        // Each row's column child, for the reader's place.
        let mut row_children: Vec<(usize, String)> = Vec::new();
        let mut children: Vec<AnyElement> = Vec::with_capacity(rows.len() + 4);
        let mut anchored: Option<usize> = None;
        if older {
            children.push(
                tracked(
                    "transcript:older",
                    div()
                        .id("transcript:older")
                        .relative()
                        .mb(zpx(20.))
                        .flex()
                        .justify_center()
                        .child(
                            Button::new("transcript:older:button")
                                .label("Show earlier turns")
                                .small()
                                .ghost()
                                .on_click(cx.listener(|this, _, _, cx| this.show_earlier(cx))),
                        ),
                )
                .into_any_element(),
            );
        }
        let divider = self.divider.clone();
        let fresh_from = (self.fresh_until)
            .filter(|until| Instant::now() < *until)
            .and(divider.as_ref().map(|(at, _)| *at));
        let card = self
            .ready
            .as_ref()
            .filter(|r| r.shows(cx))
            .map(|r| r.view());
        let before = card.as_ref().and(self.ready_before.clone());
        let goal = self.goal.as_ref().filter(|g| g.shown(cx)).map(|g| g.view());
        let goal_before = goal.as_ref().and(self.goal_before.clone());
        for (i, row) in rows.iter().enumerate() {
            for (_, it) in strips
                .iter()
                .filter(|(before, _)| before.as_deref() == Some(row.id.as_str()))
            {
                children.push(self.strip(it, cx));
            }
            if let Some(goal) = goal
                .as_ref()
                .filter(|_| goal_before.as_deref() == Some(row.id.as_str()))
            {
                children.push(goal.clone().into_any_element());
            }
            if let Some(card) = card
                .as_ref()
                .filter(|_| before.as_deref() == Some(row.id.as_str()))
            {
                children.push(div().mt(zpx(16.)).child(card.clone()).into_any_element());
            }
            if let Some((at, device)) = divider.as_ref().filter(|(at, _)| *at == i) {
                let _ = at;
                divider_child = Some(children.len());
                children.push(
                    tracked("transcript:divider", div().relative())
                        .mt(zpx(if i > 0 { 20. } else { 0. }))
                        .child(boundary(
                            &format!("New from {device}"),
                            t.info,
                            t.info.opacity(0.3),
                            cx,
                        ))
                        .into_any_element(),
                );
            }
            let element = self.row(row, cx);
            if jump.as_deref() == Some(row.id.as_str()) {
                jump_at = Some(children.len());
            }
            let tracker = format!("row:{}", row.id);
            if self.anchor.as_deref() == Some(row.id.as_str()) {
                anchored = Some(children.len());
            }
            if self.anchor_end.as_deref() == Some(row.id.as_str()) {
                self.anchor_end_at.set(Some(children.len()));
            }
            if reading {
                row_children.push((children.len(), row.id.clone()));
            }
            let element = tracked(
                tracker,
                div()
                    .relative()
                    .mt(zpx(gap(i.checked_sub(1).map(|p| &rows[p]), row)))
                    .child(element),
            );
            children.push(match fresh_from.is_some_and(|at| i >= at) {
                true => sync_in(&row.id, element),
                false => element.into_any_element(),
            });
        }
        let last_row_at = children.len().checked_sub(1).filter(|_| !rows.is_empty());
        let ends_on_reply = rows
            .last()
            .is_some_and(|r| matches!(r.body, Body::Assistant { .. }));
        if let Some(at) = anchored {
            self.anchor = None;
            self.anchor_at.set(Some(at));
        }
        self.anchor_end = None;
        // What follows the newest row waits with it while turns are held below.
        for (_, it) in strips
            .iter()
            .filter(|(before, _)| before.is_none() && !held_below)
        {
            children.push(self.strip(it, cx));
        }
        if let Some(goal) = goal.filter(|_| goal_before.is_none() && !held_below) {
            children.push(goal.into_any_element());
        }
        if let Some(card) = card.filter(|_| before.is_none() && !held_below) {
            children.push(div().mt(zpx(16.)).child(card).into_any_element());
        }
        self.built.rows = rows;
        self.painted = self.rows_rev;
        if self.held && !held_below {
            // The bars' column: the 90% content column less the avatar and its gap.
            let pane = self.scroll.bounds().size.width - zpx(40.).to_pixels(window.rem_size());
            let column = (pane * 0.9 - zpx(32.).to_pixels(window.rem_size())).max(gpui::px(0.));
            let shimmer = (self.syncing && column > gpui::px(0.)).then_some(column);
            children.push(held_placeholder(t, shimmer, window.rem_size()).into_any_element());
        }
        let queued = match held_below {
            true => Vec::new(),
            false => std::mem::take(&mut self.queued),
        };
        for (i, message) in queued.iter().enumerate() {
            let chip = self.queued_chip(i, message, cx);
            children.push(div().mt(zpx(20.)).child(chip).into_any_element());
        }
        if !held_below {
            self.queued = queued;
        }
        if ends_on_reply && !held_below && last_row_at == children.len().checked_sub(1) {
            children.push(div().h(zpx(12.)).into_any_element());
        }
        if self.stuck {
            self.scroll.scroll_to_bottom();
        }
        let (anchor_at, scroll) = (self.anchor_at.clone(), self.scroll.clone());
        let anchor_end_at = self.anchor_end_at.clone();
        let pad = zpx(20.).to_pixels(window.rem_size());
        let (seen, divider_span, model) = (
            self.divider_seen.clone(),
            self.divider_span.clone(),
            self.model.clone(),
        );
        let this = cx.entity().downgrade();
        if !reading {
            self.place.take();
        }
        let place = self.place.clone();
        // Only on the frames that need it: the listener makes gpui measure every child.
        let measure = reading
            || anchor_at.get().is_some()
            || anchor_end_at.get().is_some()
            || jump_at.is_some()
            || divider_child.is_some();
        let column = div()
            .mx_auto()
            .w(relative(0.9))
            .children(children)
            .when(measure, |el| {
                el.on_children_prepainted(move |bounds, _, cx| {
                    // An anchor or a jump moves the reader itself.
                    let moving = anchor_at.get().is_some()
                        || anchor_end_at.get().is_some()
                        || jump_at.is_some();
                    if moving {
                        place.take();
                    } else if reading && hold_place(&place, &scroll, &bounds, &row_children) {
                        redraw(&this, cx);
                    }
                    if let Some(child) = anchor_at.take().and_then(|at| bounds.get(at).copied()) {
                        let offset = scroll.offset();
                        scroll.set_offset(gpui::point(
                            offset.x,
                            offset.y + scroll.bounds().top() - child.top(),
                        ));
                        redraw(&this, cx);
                    }
                    if let Some(child) = anchor_end_at.take().and_then(|at| bounds.get(at).copied())
                    {
                        let offset = scroll.offset();
                        let bottom = scroll.bounds().bottom() - pad;
                        scroll
                            .set_offset(gpui::point(offset.x, offset.y + bottom - child.bottom()));
                        redraw(&this, cx);
                    }
                    if let Some(at) = jump_at {
                        center(&scroll, bounds.get(at));
                        let this = this.clone();
                        cx.defer(move |cx| {
                            let _ = this.update(cx, |this, cx| this.landed(cx));
                        });
                    }
                    let divider = divider_child.and_then(|at| bounds.get(at));
                    divider_span.set(divider.map(|b| {
                        let y = scroll.offset().y;
                        (b.top() - y, b.bottom() - y)
                    }));
                    if read_past(divider, scroll.bounds(), &seen) {
                        let model = model.clone();
                        cx.defer(move |cx| model.update(cx, |m, cx| m.clear_divider(cx)));
                    }
                })
            });
        let fresh = self.new_turns();
        let pill = match (fresh, held_below) {
            (0, false) => None,
            (0, true) => Some(match self.built.hidden_turns {
                0 => "Jump to latest".to_string(),
                n => turns_label(n as u64),
            }),
            (n, _) => Some(turns_label(n)),
        };
        let scroller = div()
            .id("transcript")
            .relative()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_scroll(cx.listener(Self::on_scroll))
            .p(zpx(20.))
            // WebKit's 8px scrollbar takes its width from the content while it shows.
            .when(overflows, |el| el.pr(zpx(28.)))
            .text_color(t.ink)
            .child(column);
        let rem = window.rem_size();
        let len = move |v: f32| zpx(v).to_pixels(rem);
        // Tracked outside the scroller: its probe inside would add the padding to the content.
        // `SessionView` caches this view: its root fills the slot the cache lays out.
        tracked("transcript", div().relative().size_full())
            .child(scroller)
            .child(
                Scrollbar::vertical(&self.bar)
                    .mode(ScrollbarMode::Always)
                    .styles(|s| {
                        // `::-webkit-scrollbar`: 8px, a 2px transparent border round the thumb.
                        let thumb = |s: ScrollbarThumbStyle, c| {
                            s.bg(c).width(len(4.)).inset(len(2.)).radius(len(9999.))
                        };
                        s.track(|s| s.bg(gpui::transparent_black()).width(len(8.)))
                            .thumb(|s| thumb(s, t.panel_2))
                            .thumb_hover(|s| thumb(s, t.edge))
                            .thumb_active(|s| thumb(s, t.edge))
                    }),
            )
            .when_some(pill, |el, label| el.child(latest_pill(label, cx)))
    }
}

pub(super) const FRESH: Duration = Duration::from_millis(400);

/// `animate-sync-in`: a one-shot rise and fade, eased as `cubic-bezier(0.16,1,0.3,1)`.
fn sync_in(id: &str, row: impl IntoElement) -> AnyElement {
    let ease = |t: f32| {
        if t >= 1. {
            1.
        } else {
            1. - 2f32.powf(-10. * t)
        }
    };
    div()
        .relative()
        .child(row)
        .with_animation(
            SharedString::from(format!("sync-in:{id}")),
            Animation::new(Duration::from_millis(280)).with_easing(ease),
            |el, d| el.opacity(d).top(zpx(4. * (1. - d))),
        )
        .into_any_element()
}
