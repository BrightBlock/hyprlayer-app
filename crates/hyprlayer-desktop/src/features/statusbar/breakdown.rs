//! The status bar's context pop-up on a chat that measured its own context.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, Entity, FontWeight, InteractiveElement as _,
    IntoElement as _, ParentElement as _, Pixels, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, div, relative,
};
use hyprlayer_models::{ContextBreakdown, ContextItem, ContextKind};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::popover;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::cluster::{SessionControls, meter_colors, separator};
use crate::events::{Topic, for_session_context};
use crate::format::format_tokens;
use crate::query::{Query, fetch};
use crate::services::Services;
use crate::status_controls::{ContextUse, of_window};

type Read = Entity<Query<String, Option<ContextBreakdown>>>;

/// One open pop-up: its read lives and dies with it.
pub(super) struct Breakdown {
    session: String,
    read: Read,
    opened: HashSet<String>,
    scroll: ScrollHandle,
    _read: Subscription,
}

impl Breakdown {
    pub(super) fn open(
        session: String,
        services: &Services,
        cx: &mut Context<SessionControls>,
    ) -> Self {
        let (connection, io) = (services.connection.clone(), services.io.clone());
        if let Some(client) = connection.read(cx).client() {
            let id = session.clone();
            io.handle().spawn(async move {
                if !client.server_features().session_context {
                    return;
                }
                // server-compat: gated on session_context
                if let Err(e) = client.refresh_session_context(id).await {
                    log::warn!("refreshing a session's context failed: {}", e.message);
                }
            });
        }
        let read = cx.new(|cx| {
            Query::new(
                session.clone(),
                &[Topic::SessionContext],
                fetch(|client, id: String| async move {
                    if !client.server_features().session_context {
                        return Ok(None);
                    }
                    // server-compat: gated on session_context
                    client.get_session_context_breakdown(id).await
                }),
                connection,
                io,
                cx,
            )
            .with_scope(for_session_context(session.clone()))
        });
        Self {
            session,
            _read: cx.observe(&read, |_, _, cx| cx.notify()),
            read,
            opened: HashSet::new(),
            scroll: ScrollHandle::new(),
        }
    }

    pub(super) fn is_for(&self, session: &str) -> bool {
        self.session == session
    }

    pub(super) fn toggle(&mut self, path: String) {
        if !self.opened.remove(&path) {
            self.opened.insert(path);
        }
    }

    pub(super) fn sheet(&self, cx: &App) -> Option<Sheet> {
        let read = self.read.read(cx).last()?.as_ref()?;
        Some(Sheet::of(read, &self.opened, self.scroll.clone()))
    }
}

struct Line {
    path: String,
    name: String,
    tokens: u32,
    share: Option<String>,
    kind: ContextKind,
    depth: usize,
    /// `None` on a row with nothing under it.
    open: Option<bool>,
}

pub(super) struct Sheet {
    tokens: u32,
    window: u32,
    percent: u32,
    buffer: u32,
    lines: Vec<Line>,
    scroll: ScrollHandle,
}

fn share(tokens: u32, window: u32) -> String {
    match tokens {
        0 => "0%".into(),
        _ => format!(
            "{:.1}%",
            (f64::from(tokens) * 1000. / f64::from(window)).round() / 10.
        ),
    }
}

struct Laid<'a> {
    window: u32,
    kind: ContextKind,
    opened: &'a HashSet<String>,
}

impl Laid<'_> {
    fn lines(
        &self,
        path: String,
        name: &str,
        tokens: u32,
        items: &[ContextItem],
        depth: usize,
    ) -> Vec<Line> {
        let open = (!items.is_empty()).then(|| self.opened.contains(&path));
        let under = items
            .iter()
            .filter(|_| open == Some(true))
            .flat_map(|item| {
                let path = format!("{path}/{}", item.name);
                self.lines(path, &item.name, item.tokens, &item.items, depth + 1)
            })
            .collect::<Vec<_>>();
        let line = Line {
            path,
            name: name.to_string(),
            tokens,
            share: (self.kind != ContextKind::Deferred).then(|| share(tokens, self.window)),
            kind: self.kind,
            depth,
            open,
        };
        std::iter::once(line).chain(under).collect()
    }
}

impl Sheet {
    fn of(read: &ContextBreakdown, opened: &HashSet<String>, scroll: ScrollHandle) -> Self {
        let lines = read.rows.iter().flat_map(|row| {
            let laid = Laid {
                window: read.window,
                kind: row.kind,
                opened,
            };
            laid.lines(row.name.clone(), &row.name, row.tokens, &row.items, 0)
        });
        Self {
            tokens: read.tokens,
            window: read.window,
            percent: read.percent,
            buffer: (read.rows.iter())
                .filter(|row| row.kind == ContextKind::Buffer)
                .map(|row| row.tokens)
                .sum(),
            lines: lines.collect(),
            scroll,
        }
    }

    /// The meter's own figures, for the frames before the first read lands.
    pub(super) fn unread(usage: ContextUse) -> Option<Self> {
        let ContextUse::Measured {
            tokens,
            window,
            percent,
        } = usage
        else {
            return None;
        };
        Some(Self {
            tokens,
            window: window.get(),
            percent,
            buffer: 0,
            lines: Vec::new(),
            scroll: ScrollHandle::new(),
        })
    }

    pub(super) fn dump(&self) -> Value {
        json!({
            "figures": of_window(self.tokens, self.window),
            "percent": self.percent,
            "rows": self.lines.iter().map(|line| json!({
                "name": line.name,
                "tokens": format_tokens(line.tokens),
                "share": line.share,
                "kind": line.kind,
                "depth": line.depth,
                "open": line.open,
            })).collect::<Vec<_>>(),
        })
    }

    pub(super) fn render(
        &self,
        max_h: Pixels,
        controls: &WeakEntity<SessionControls>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let scrolled = self.scroll.offset().y < Pixels::ZERO;
        let first_deferred = (self.lines.iter())
            .position(|line| line.kind == ContextKind::Deferred)
            .filter(|at| *at > 0);
        let rows = self.lines.iter().enumerate().flat_map(|(at, line)| {
            let rule =
                (Some(at) == first_deferred).then(|| separator(t).mx(zpx(4.)).into_any_element());
            rule.into_iter().chain([line.render(controls, t)])
        });
        tracked(
            "status:ctx:popover",
            popover::panel(cx)
                .relative()
                .w(zpx(360.))
                .p_0()
                .max_h(max_h)
                .child(
                    self.head(t)
                        .when(scrolled, |el| el.border_b_1().border_color(t.edge)),
                )
                .child(
                    div()
                        .id("status:ctx:rows")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .px(zpx(4.))
                        .flex()
                        .flex_col()
                        .children(rows)
                        .child(div().flex_none().h(zpx(6.))),
                ),
        )
        .into_any_element()
    }

    fn head(&self, t: Tokens) -> Div {
        let (fill, ink, weight) = meter_colors(self.percent, t);
        let of_bar = |tokens: u32| relative((tokens as f32 / self.window as f32).min(1.));
        div()
            .flex_none()
            .px(zpx(12.))
            .pt(zpx(12.))
            .pb(zpx(8.))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .child(
                        div()
                            .flex_1()
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child("Context"),
                    )
                    .child(
                        div()
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(of_window(self.tokens, self.window)),
                    )
                    .child(
                        div()
                            .w(zpx(42.))
                            .flex()
                            .justify_end()
                            .typed(Type::Meta)
                            .font_weight(weight)
                            .text_color(ink)
                            .child(format!("{}%", self.percent)),
                    ),
            )
            .child(
                div()
                    .mt(zpx(8.))
                    .h(zpx(6.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(t.edge)
                    .flex()
                    .justify_between()
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .w(of_bar(self.tokens))
                            .bg(fill),
                    )
                    .child(
                        div()
                            .h_full()
                            .w(of_bar(self.buffer))
                            .bg(t.ink_4.opacity(0.35)),
                    ),
            )
    }
}

impl Line {
    fn render(&self, controls: &WeakEntity<SessionControls>, t: Tokens) -> AnyElement {
        let ink = match (self.depth, self.kind) {
            (0, ContextKind::Used) => t.ink,
            _ => t.ink_dim,
        };
        let figure = |width: f32, ink, text: String| {
            div()
                .w(zpx(width))
                .flex_none()
                .flex()
                .justify_end()
                .typed(Type::Meta)
                .text_color(ink)
                .child(text)
        };
        let id = SharedString::from(format!("status:ctx:row:{}", self.path));
        let (controls, path) = (controls.clone(), self.path.clone());
        tracked_with(
            || id.clone(),
            div()
                .id(id.clone())
                .relative()
                .flex_none()
                .h(zpx(24.))
                .flex()
                .items_center()
                .rounded(zpx(3.))
                .pl(zpx(4. + 14. * self.depth as f32))
                .pr(zpx(8.))
                .when(self.open.is_some(), |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.panel_2))
                        .on_click(move |_, _, cx| {
                            let _ = controls
                                .update(cx, |this, cx| this.toggle_context_row(path.clone(), cx));
                        })
                })
                .child(
                    div()
                        .w(zpx(16.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .text_color(t.ink_4)
                        .children(self.open.map(|open| {
                            let key = if open {
                                Key::ChevronDown
                            } else {
                                Key::ChevronRight
                            };
                            icon(key, Size::Xs)
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typed(if self.depth == 0 {
                            Type::Ui
                        } else {
                            Type::UiSm
                        })
                        .text_color(ink)
                        .child(SharedString::from(self.name.clone())),
                )
                .child(figure(58., t.ink_dim, format_tokens(self.tokens)))
                .child(figure(50., ink, self.share.clone().unwrap_or_default())),
        )
        .into_any_element()
    }
}
