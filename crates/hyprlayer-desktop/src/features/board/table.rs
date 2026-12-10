//! `PipelineTable`: one row per live agent or per workstream, with a detail column for the
//! selected row.

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, AnyElement, App, ClickEvent, Context, Div, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use hyprlayer_models::{Stage, TaskProgress};
use hyprlayer_ui::button::icon_button;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{bordered, segment};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{tip, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::row::{agent_rows, workstream_rows, ContextUse, Inputs, RowState, TableRow, Ws};
use super::{BoardFrame, BoardView, TableRows};
use crate::format::{clock_time, now_ms, running_elapsed, Hour};

/// Column widths in px, in the order the table shows them.
mod width {
    pub const STATE: f32 = 96.0;
    pub const TIME: f32 = 58.0;
    pub const WORKSTREAM: f32 = 200.0;
    pub const AGENT: f32 = 196.0;
    pub const TASKS: f32 = 52.0;
    pub const CONTEXT: f32 = 56.0;
    /// Shown only while the detail column is closed, with Now taking the rest.
    pub const HARNESS: f32 = 60.0;
    pub const DETAIL: f32 = 280.0;
    pub const DETAIL_KEY: f32 = 84.0;
}

const GAP: f32 = 16.0;
const DOT: f32 = 7.0;
const PILL: (f32, f32) = (46.0, 18.0);
const METER: (f32, f32) = (48.0, 6.0);
/// Context use reads amber from this percent, red from the next.
const CONTEXT_WARN: u32 = 70;
const CONTEXT_FULL: u32 = 90;

/// `1m 09s` since the turn began; `None` between turns.
fn time_text(turn_started_at: Option<f64>, now: f64) -> Option<String> {
    turn_started_at.map(|start| running_elapsed(now - start))
}

fn tasks_text(tasks: &TaskProgress) -> String {
    format!("{}/{}", tasks.done, tasks.total)
}

fn task_share(tasks: &TaskProgress) -> f32 {
    (tasks.done as f32 / tasks.total.max(1) as f32).min(1.0)
}

/// `259,059`.
fn grouped(n: u32) -> String {
    let digits = n.to_string();
    let head = digits.len() % 3;
    digits
        .char_indices()
        .fold(String::new(), |mut out, (i, c)| {
            if i > 0 && (i + 3 - head).is_multiple_of(3) {
                out.push(',');
            }
            out.push(c);
            out
        })
}

/// `259,059 of 1,000,000 tokens (26%)`.
fn context_exact(context: ContextUse) -> String {
    format!(
        "{} of {} tokens ({}%)",
        grouped(context.tokens),
        grouped(context.window),
        context.percent
    )
}

fn context_tip(context: ContextUse) -> String {
    format!("{}% of the context window used", context.percent)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fill {
    Calm,
    Warn,
    Full,
}

fn fill(percent: u32) -> Fill {
    match percent {
        p if p >= CONTEXT_FULL => Fill::Full,
        p if p >= CONTEXT_WARN => Fill::Warn,
        _ => Fill::Calm,
    }
}

/// `claude · opus 5.5`.
fn harness_line(row: &TableRow) -> Option<String> {
    row.agent.as_ref().map(|a| match &a.model {
        Some(model) => format!("{} · {model}", a.harness),
        None => a.harness.clone(),
    })
}

fn tasks_line(tasks: &TaskProgress) -> String {
    match &tasks.active {
        Some(active) => format!("{} · now: {active}", tasks_text(tasks)),
        None => tasks_text(tasks),
    }
}

fn dot_color(state: RowState, t: &Tokens) -> Hsla {
    match state {
        RowState::NeedsYou => t.warn,
        RowState::Working => t.info,
        RowState::Failed => t.bad,
        RowState::Finished => t.ok,
        RowState::Idle => t.ink_4,
    }
}

fn state_label(state: RowState, t: &Tokens) -> Div {
    let label = div().min_w_0().truncate().child(state.label());
    match state {
        RowState::NeedsYou => label.text_color(t.warn).font_weight(FontWeight::SEMIBOLD),
        RowState::Working => label.text_color(t.ink),
        RowState::Failed => label.text_color(t.bad),
        RowState::Finished => label.text_color(t.ink_2),
        RowState::Idle => label.text_color(t.ink_dim),
    }
}

fn cell(width: f32) -> Div {
    div()
        .w(zpx(width))
        .flex_none()
        .flex()
        .items_center()
        .overflow_hidden()
}

fn text_cell(width: f32, text: impl Into<SharedString>) -> Div {
    cell(width).child(div().min_w_0().truncate().child(text.into()))
}

fn mono(el: Div) -> Div {
    el.font_family(fonts::MONO).typed(Type::Meta)
}

fn state_cell(state: RowState, t: &Tokens) -> Div {
    cell(width::STATE)
        .gap(zpx(DOT))
        .child(
            div()
                .flex_none()
                .size(zpx(DOT))
                .rounded_full()
                .bg(dot_color(state, t)),
        )
        .child(state_label(state, t))
}

fn agent_cell(row: &TableRow, t: &Tokens) -> Div {
    let title = row
        .agent
        .as_ref()
        .map(|a| a.title.clone().unwrap_or_else(|| a.harness.clone()));
    cell(width::AGENT)
        .gap(zpx(6.0))
        .text_color(t.ink_2)
        .children(title.map(|title| div().min_w_0().truncate().child(title)))
        .children((row.others > 0).then(|| {
            mono(div().flex_none())
                .text_color(t.ink_4)
                .child(format!("+{}", row.others))
        }))
}

fn tasks_cell(tasks: Option<&TaskProgress>, t: &Tokens) -> Div {
    cell(width::TASKS).children(tasks.map(|tasks| {
        div()
            .relative()
            .flex_none()
            .w(zpx(PILL.0))
            .h(zpx(PILL.1))
            .rounded(zpx(3.0))
            .overflow_hidden()
            .bg(t.edge)
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(relative(task_share(tasks)))
                    .bg(t.ok.opacity(0.32)),
            )
            .child(
                mono(div().relative())
                    .text_color(t.ink)
                    .child(tasks_text(tasks)),
            )
    }))
}

fn context_cell(key: &str, context: Option<ContextUse>, t: &Tokens) -> Div {
    cell(width::CONTEXT).children(context.map(|context| {
        let bar = match fill(context.percent) {
            Fill::Calm => t.ink_dim,
            Fill::Warn => t.warn,
            Fill::Full => t.bad,
        };
        div()
            .id(SharedString::from(format!("table-context:{key}")))
            .flex_none()
            .w(zpx(METER.0))
            .h(zpx(METER.1))
            .rounded(zpx(METER.1 / 2.0))
            .overflow_hidden()
            .bg(t.edge)
            .tooltip(tip(context_tip(context)))
            .child(
                div()
                    .h_full()
                    .w(relative(context.percent.min(100) as f32 / 100.0))
                    .bg(bar),
            )
    }))
}

fn head_row(wide: bool, rows: TableRows, t: &Tokens) -> Div {
    let head = |width: f32, label: &'static str| text_cell(width, label);
    let agent = match rows {
        TableRows::Agents => "AGENT",
        TableRows::Workstreams => "AGENT (MOST URGENT)",
    };
    div()
        .h(zpx(26.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(GAP))
        .px(zpx(10.0))
        .typed(Type::Label)
        .text_color(t.ink_4)
        .child(head(width::STATE, "STATE"))
        .child(head(width::TIME, "TIME"))
        .child(head(width::WORKSTREAM, "WORKSTREAM"))
        .child(head(width::AGENT, agent))
        .child(head(width::TASKS, "TASKS"))
        .child(head(width::CONTEXT, "CONTEXT"))
        .when(wide, |el| {
            el.child(head(width::HARNESS, "HARNESS"))
                .child(div().flex_1().min_w_0().child("NOW"))
        })
}

/// One label and its value in the detail column; nothing when there's no value.
fn detail(label: &'static str, value: Option<Div>, t: &Tokens) -> Option<Div> {
    value.map(|value| {
        div()
            .flex()
            .flex_col()
            .gap(zpx(3.0))
            .mb(zpx(12.0))
            .child(
                div()
                    .w(zpx(width::DETAIL_KEY))
                    .typed(Type::Label)
                    .font_family(fonts::MONO)
                    .text_color(t.ink_4)
                    .child(label),
            )
            .child(value.text_color(t.ink_2).min_w_0())
    })
}

impl BoardView {
    fn table_rows(&self, project: &str, frame: &BoardFrame, cx: &App) -> Vec<TableRow> {
        let settings = self.services.app_settings(cx);
        let lead = self.lead_for(project, cx).and_then(|l| l.session_id);
        let ptys = (self.services.ptys.read(cx).last()).map_or(&[][..], Vec::as_slice);
        let sessions = (self.services.sessions.read(cx).last()).map_or(&[][..], Vec::as_slice);
        let workstreams: Vec<Ws<'_>> = (frame.all.iter())
            .map(|w| Ws {
                id: &w.item.id,
                title: &w.item.title,
                branch: &w.item.branch,
            })
            .collect();
        let inputs = Inputs {
            workstreams: &workstreams,
            live: &frame.live,
            lead_session: lead.as_deref(),
            ptys,
            sessions,
            settings: settings.as_ref(),
        };
        match self.props.table_rows {
            TableRows::Agents => agent_rows(&inputs),
            TableRows::Workstreams => workstream_rows(&inputs),
        }
    }

    pub(super) fn render_table(
        &mut self,
        project: &str,
        frame: &BoardFrame,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let now = now_ms();
        let rows = self.table_rows(project, frame, cx);
        let ticking = (rows.iter()).any(|r| {
            r.agent
                .as_ref()
                .is_some_and(|a| a.turn_started_at.is_some())
        });
        self.retick_table(ticking, cx);
        let wide = self.props.details_hidden;
        let selected = (self.table_selected.as_ref())
            .and_then(|key| rows.iter().position(|r| &r.key == key))
            .unwrap_or(0);
        let inspector = (!wide)
            .then(|| rows.get(selected))
            .flatten()
            .map(|row| self.render_detail(row, now, cx));
        let table = div()
            .id("table")
            .flex_1()
            .min_w_0()
            .overflow_y_scroll()
            .px(zpx(14.0))
            .pt(zpx(8.0))
            .pb(zpx(6.0))
            .flex()
            .flex_col()
            .child(head_row(wide, self.props.table_rows, &t))
            .children(rows.iter().enumerate().map(|(i, r)| {
                let key = format!("table-row:{}", r.key);
                let asking = r.state == RowState::NeedsYou;
                let time = r
                    .agent
                    .as_ref()
                    .and_then(|a| time_text(a.turn_started_at, now));
                let agent = r.agent.as_ref();
                tracked(
                    key.clone(),
                    row(SharedString::from(key), Tier::Standard, cx)
                        .gap(zpx(GAP))
                        .typed(Type::Ui)
                        .when(i == selected && !wide, |el| {
                            el.bg(t.accent_soft).child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .bottom_0()
                                    .w(zpx(2.0))
                                    .bg(t.accent),
                            )
                        })
                        .on_click(self.on_table_click(r, cx))
                        .child(state_cell(r.state, &t))
                        .child(
                            mono(cell(width::TIME))
                                .text_color(if asking { t.warn } else { t.ink_2 })
                                .children(time),
                        )
                        .child(
                            text_cell(width::WORKSTREAM, r.workstream.clone())
                                .text_color(t.ink)
                                .when(r.lead, |el| el.font_weight(FontWeight::SEMIBOLD)),
                        )
                        .child(agent_cell(r, &t))
                        .child(tasks_cell(agent.and_then(|a| a.tasks.as_ref()), &t))
                        .child(context_cell(&r.key, agent.and_then(|a| a.context), &t))
                        .when(wide, |el| {
                            el.child(
                                mono(text_cell(
                                    width::HARNESS,
                                    agent.map(|a| a.harness.clone()).unwrap_or_default(),
                                ))
                                .text_color(t.info),
                            )
                            .child(
                                mono(div().flex_1().min_w_0().truncate())
                                    .text_color(t.ink_dim)
                                    .child(r.now().unwrap_or_default().to_string()),
                            )
                        }),
                )
            }));
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(table)
            .children(inspector)
            .into_any_element()
    }

    fn render_detail(&self, row: &TableRow, now: f64, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let agent = row.agent.as_ref();
        let text = |s: String| div().child(s);
        let mono_text = |s: String| mono(div()).child(s);
        let time = agent.and_then(|a| {
            let start = a.turn_started_at?;
            Some(format!(
                "{}, turn started {}",
                time_text(Some(start), now)?,
                clock_time(start, Hour::Numeric)
            ))
        });
        let workstream = div()
            .flex()
            .flex_wrap()
            .gap_x(zpx(6.0))
            .child(row.workstream.clone())
            .child(mono(div()).text_color(t.ink_4).child(row.branch.clone()));
        let close = cx.listener(|board, _: &ClickEvent, _, cx| board.set_details_hidden(true, cx));
        div()
            .id("table-detail")
            .w(zpx(width::DETAIL))
            .flex_none()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(t.edge)
            .bg(t.panel)
            .pt(zpx(10.0))
            .pr(zpx(12.0))
            .pb(zpx(14.0))
            .pl(zpx(18.0))
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(
                        div()
                            .flex_1()
                            .typed(Type::Label)
                            .font_family(fonts::MONO)
                            .text_color(t.ink_4)
                            .child("DETAIL"),
                    )
                    .child(tracked(
                        "table-detail-close",
                        icon_button("table-detail-close", false, false, cx)
                            .size(zpx(28.0))
                            .on_click(close)
                            .child(icon(Key::Close, Size::Xs)),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .typed(Type::Ui)
                    .children(detail(
                        "STATE",
                        Some(text(row.state.label().into()).text_color(t.ink)),
                        &t,
                    ))
                    .children(detail(
                        "AGENT",
                        agent.and_then(|a| a.title.clone()).map(text),
                        &t,
                    ))
                    .children(detail("TIME", time.map(mono_text), &t))
                    .children(detail("HARNESS", harness_line(row).map(mono_text), &t))
                    .children(detail("WORKSTREAM", Some(workstream), &t))
                    .children(detail(
                        "TASKS",
                        agent
                            .and_then(|a| a.tasks.as_ref())
                            .map(tasks_line)
                            .map(text),
                        &t,
                    ))
                    .children(detail(
                        "NOW",
                        row.now().map(|now| mono_text(now.to_string())),
                        &t,
                    ))
                    .children(detail(
                        "CONTEXT",
                        agent
                            .and_then(|a| a.context)
                            .map(context_exact)
                            .map(mono_text),
                        &t,
                    )),
            )
            .into_any_element()
    }

    /// The Workstreams/Agents switch and the Details toggle.
    pub(super) fn render_table_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let by = self.props.table_rows;
        let option =
            |id: &'static str, label: &'static str, this: TableRows, cx: &mut Context<Self>| {
                tracked(
                    id,
                    segment(id, by == this, cx)
                        .on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                            board.props.table_rows = this;
                            let _ = board.nav.update(cx, |n, _| {
                                n.state.table_rows = this;
                                n.save();
                            });
                            cx.notify();
                        }))
                        .child(label),
                )
            };
        let open = !self.props.details_hidden;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(12.0))
            .child(
                bordered(cx)
                    .child(option(
                        "table-rows-workstreams",
                        "Workstreams",
                        TableRows::Workstreams,
                        cx,
                    ))
                    .child(option("table-rows-agents", "Agents", TableRows::Agents, cx)),
            )
            .child(
                bordered(cx).child(tracked(
                    "table-details",
                    segment("table-details", open, cx)
                        .gap(zpx(6.0))
                        .on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                            board.set_details_hidden(open, cx)
                        }))
                        .child(icon(Key::Panels, Size::Xs))
                        .child("Details"),
                )),
            )
            .into_any_element()
    }

    fn set_details_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        self.props.details_hidden = hidden;
        let _ = self.nav.update(cx, |n, _| {
            n.state.table_details_hidden = hidden;
            n.save();
        });
        cx.notify();
    }

    /// A click selects the row for the detail column; a double click opens its agent.
    fn on_table_click(
        &self,
        row: &TableRow,
        cx: &Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let (board, nav) = (cx.weak_entity(), self.nav.clone());
        let (key, workstream, session) = (
            row.key.clone(),
            row.workstream_id.clone(),
            row.session.clone(),
        );
        move |event, _, cx| match event.click_count() {
            1 => {
                let _ = board.update(cx, |b, cx| {
                    b.table_selected = Some(key.clone());
                    cx.notify();
                });
            }
            _ => {
                let _ = nav.update(cx, |n, cx| {
                    n.open_workstream(&workstream, cx);
                    if let Some(session) = &session {
                        n.select_session_tab(&workstream, session, Stage::General, cx);
                    }
                });
            }
        }
    }

    /// Ticks only while some row's turn runs, so an idle table costs no frames.
    fn retick_table(&mut self, ticking: bool, cx: &mut Context<Self>) {
        match (ticking, self.table_tick.is_some()) {
            (true, false) => {
                self.table_tick = Some(cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }));
            }
            (false, true) => self.table_tick = None,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(tokens: u32, window: u32, percent: u32) -> ContextUse {
        ContextUse {
            tokens,
            window,
            percent,
        }
    }

    fn tasks(done: u32, total: u32, active: Option<&str>) -> TaskProgress {
        TaskProgress {
            done,
            total,
            active: active.map(str::to_string),
        }
    }

    #[test]
    fn time_reads_the_running_turn_as_a_clock_does() {
        assert_eq!(time_text(Some(0.0), 69_000.0).as_deref(), Some("1m 09s"));
        assert_eq!(time_text(Some(0.0), 12_400.0).as_deref(), Some("12s"));
        assert_eq!(time_text(Some(0.0), 3_780_000.0).as_deref(), Some("1h 03m"));
        assert_eq!(time_text(None, 69_000.0), None, "no turn, no time");
    }

    #[test]
    fn tasks_read_done_of_total_and_name_the_one_running() {
        assert_eq!(tasks_text(&tasks(1, 4, None)), "1/4");
        assert_eq!(task_share(&tasks(1, 4, None)), 0.25);
        assert_eq!(task_share(&tasks(0, 0, None)), 0.0);
        assert_eq!(tasks_line(&tasks(9, 14, None)), "9/14");
        assert_eq!(
            tasks_line(&tasks(1, 4, Some("Wire the glance"))),
            "1/4 · now: Wire the glance"
        );
    }

    #[test]
    fn context_reads_exact_tokens_and_warns_near_full() {
        assert_eq!(
            context_exact(context(259_059, 1_000_000, 26)),
            "259,059 of 1,000,000 tokens (26%)"
        );
        assert_eq!(
            context_exact(context(512, 200_000, 0)),
            "512 of 200,000 tokens (0%)"
        );
        assert_eq!(
            context_tip(context(1, 1, 26)),
            "26% of the context window used"
        );
        assert_eq!(fill(69), Fill::Calm);
        assert_eq!(fill(CONTEXT_WARN), Fill::Warn);
        assert_eq!(fill(89), Fill::Warn);
        assert_eq!(fill(CONTEXT_FULL), Fill::Full);
    }

    #[test]
    fn grouping_puts_a_comma_every_three_digits() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(48_000), "48,000");
        assert_eq!(grouped(1_000_000), "1,000,000");
    }
}
