//! `PipelineTable`: one row per live agent or per workstream, with a detail column for the
//! selected row.

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, ClickEvent, Context, Div, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window,
};
use hyprlayer_models::{Stage, TaskProgress};
use hyprlayer_ui::brand::mark;
use hyprlayer_ui::button::icon_button;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::meter::{meter, segments, Fill, Palette};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::{bordered, segment};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{tip, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::row::{agent_rows, workstream_rows, ContextUse, Inputs, RowState, TableRow, Ws};
use super::{BoardFrame, BoardView, TableRows};
use crate::format::{clock_time, now_ms, running_elapsed, Hour};

/// Column widths in px, in the order the table shows them. The heading and every row take the same
/// flex inputs, never sized from a cell's content, so cells line up under their headings: fixed
/// columns hold their width, Workstream and Agent shrink alike from one basis, and Now takes what's
/// left. Each fixed width fits its widest realistic value or its heading, whichever is wider: mono
/// glyphs are 0.6em, headings add +70 tracking.
mod width {
    /// The dot and "Needs you".
    pub const STATE: f32 = 80.0;
    /// "59m 59s"; an hour reads "1h 03m".
    pub const TIME: f32 = 50.0;
    /// Workstream's and Agent's basis, about 30 characters of a title; they shrink alike to
    /// `FREE_MIN` and grow alike to `FREE_MAX`, truncating.
    pub const FREE: f32 = 220.0;
    pub const FREE_MIN: f32 = 120.0;
    pub const FREE_MAX: f32 = 360.0;

    /// The task meter and "12/12".
    pub const TASKS: f32 = 96.0;
    /// The meter, and the "CONTEXT" heading.
    pub const CONTEXT: f32 = 48.0;
    /// The cell shows only the vendor's mark; the "HARNESS" heading sets the width.
    pub const HARNESS: f32 = 48.0;
    /// Now's least width.
    pub const NOW_MIN: f32 = 160.0;
    pub const DETAIL: f32 = 280.0;
    pub const DETAIL_KEY: f32 = 84.0;
}

const GAP: f32 = 16.0;
/// The heading's and each row's horizontal padding, per side.
const ROW_PAD: f32 = 10.0;
/// The table's own horizontal padding, per side.
const TABLE_PAD: f32 = 14.0;
const DOT: f32 = 7.0;
/// One segment per task up to this many; a longer list falls back to a ticked proportional fill.
const MAX_SEGMENTS: u32 = 12;
const TASK_METER_W: f32 = 56.0;
const CONTEXT_METER_W: f32 = 48.0;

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

/// Whether each task gets its own segment.
fn whole_segments(tasks: &TaskProgress) -> bool {
    (1..=MAX_SEGMENTS).contains(&tasks.total)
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

/// Which columns the table shows. State, Time, Workstream, Harness and Now always show; on a
/// narrow page Tasks, then Context, then Agent drop out so Workstream keeps its least width and
/// Now its own. Agent goes last because the detail column, open or a click away, names it too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Columns {
    agent: bool,
    tasks: bool,
    context: bool,
}

impl Columns {
    const ALL: Columns = Columns {
        agent: true,
        tasks: true,
        context: true,
    };

    /// The columns for a page `page_width` wide: the board's width beside the rail and sidebar,
    /// from the window, never measured from the table. `details` is whether the detail column,
    /// and its 1px edge, takes its share.
    fn fitting(details: bool, page_width: f32) -> Self {
        let detail = if details { width::DETAIL + 1.0 } else { 0.0 };
        let room = page_width - detail - TABLE_PAD * 2.0;
        let fewer = [
            Columns::ALL,
            Columns {
                tasks: false,
                ..Columns::ALL
            },
            Columns {
                tasks: false,
                context: false,
                ..Columns::ALL
            },
        ];
        let fewest = Columns {
            agent: false,
            tasks: false,
            context: false,
        };
        fewer
            .into_iter()
            .find(|c| c.least_width() <= room)
            .unwrap_or(fewest)
    }

    /// The columns' least widths, in order: the free ones at their least, Now at its own.
    fn least_widths(self) -> Vec<f32> {
        use width::*;
        [
            Some(STATE),
            Some(TIME),
            Some(FREE_MIN),
            self.agent.then_some(FREE_MIN),
            self.tasks.then_some(TASKS),
            self.context.then_some(CONTEXT),
            Some(HARNESS),
            Some(NOW_MIN),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// The heading's and each row's least width; a table narrower than this, which `fitting`
    /// only allows on a page too narrow for even the fewest columns, scrolls sideways.
    fn least_width(self) -> f32 {
        let widths = self.least_widths();
        widths.iter().sum::<f32>() + GAP * (widths.len() - 1) as f32 + ROW_PAD * 2.0
    }
}

/// Workstream's and Agent's share of spare width against Now's 1: Now takes most of it, and
/// once both reach `FREE_MAX` all of it.
const FREE_GROW: f32 = 0.2;
const _: () = assert!(width::FREE_MIN < width::FREE && width::FREE < width::FREE_MAX);
const _: () = assert!(FREE_GROW > 0.0 && FREE_GROW < 1.0);

/// Workstream and Agent, on the heading and every row: one basis, shrinking alike to the least.
fn free_cell() -> Div {
    div()
        .flex_basis(zpx(width::FREE))
        .flex_grow(FREE_GROW)
        .flex_shrink_1()
        .min_w(zpx(width::FREE_MIN))
        .max_w(zpx(width::FREE_MAX))
        .flex()
        .items_center()
        .overflow_hidden()
}

fn free_text_cell(text: impl Into<SharedString>) -> Div {
    free_cell().child(div().min_w_0().truncate().child(text.into()))
}

/// Now: the rest of the row, on one line, truncated at its right edge.
fn now_cell() -> Div {
    div().flex_1().min_w(zpx(width::NOW_MIN)).truncate()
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
    free_cell()
        .gap(zpx(6.0))
        .text_color(t.ink_2)
        .children(title.map(|title| div().min_w_0().truncate().child(title)))
        .children((row.others > 0).then(|| {
            mono(div().flex_none())
                .text_color(t.ink_4)
                .child(format!("+{}", row.others))
        }))
}

/// The row to show in the detail column: the selected key's, else the first, else none.
fn selected_index<'a>(
    mut keys: impl Iterator<Item = &'a str> + Clone,
    selected: Option<&str>,
) -> Option<usize> {
    let first = keys.clone().next().map(|_| 0);
    selected
        .and_then(|sel| keys.position(|k| k == sel))
        .or(first)
}

fn tasks_cell(tasks: Option<&TaskProgress>, p: Palette, t: &Tokens) -> Div {
    cell(width::TASKS).children(tasks.map(|tasks| {
        let bar = if whole_segments(tasks) {
            segments(tasks.done.min(tasks.total), tasks.total, p.ok, p)
        } else {
            meter(task_share(tasks) * 100.0, None, Fill::Solid(p.ok), p)
        };
        div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .child(bar.w(zpx(TASK_METER_W)).flex_none())
            .child(
                mono(div().flex_none())
                    .text_color(t.ink)
                    .child(tasks_text(tasks)),
            )
    }))
}

fn context_cell(key: &str, context: Option<ContextUse>, p: Palette) -> Div {
    cell(width::CONTEXT).children(context.map(|context| {
        div()
            .id(SharedString::from(format!("table-context:{key}")))
            .flex_none()
            .w(zpx(CONTEXT_METER_W))
            .tooltip(tip(context_tip(context)))
            .child(meter(context.percent as f32, None, Fill::Gradient, p).w_full())
    }))
}

/// The vendor's mark, named in full by its tooltip; the harness's name when it has no mark.
fn harness_cell(row: &TableRow, t: &Tokens) -> Div {
    let agent = row.agent.as_ref();
    match (agent.and_then(|a| a.brand), harness_line(row)) {
        (Some(brand), Some(line)) => cell(width::HARNESS).child(
            div()
                .id(SharedString::from(format!("table-harness:{}", row.key)))
                .flex_none()
                .text_color(t.ink_2)
                .tooltip(tip(line))
                .child(mark(brand, Size::Sm)),
        ),
        _ => mono(text_cell(
            width::HARNESS,
            agent.map(|a| a.harness.clone()).unwrap_or_default(),
        ))
        .text_color(t.info),
    }
}

fn head_row(columns: Columns, rows: TableRows, t: &Tokens) -> Div {
    let head = |width: f32, label: &'static str| text_cell(width, label);
    let agent = match rows {
        TableRows::Agents => "AGENT",
        TableRows::Workstreams => "AGENT (MOST URGENT)",
    };
    div()
        .h(zpx(26.0))
        .min_w(zpx(columns.least_width()))
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(GAP))
        .px(zpx(ROW_PAD))
        .typed(Type::Label)
        .text_color(t.ink_4)
        .child(head(width::STATE, "STATE"))
        .child(head(width::TIME, "TIME"))
        .child(free_text_cell("WORKSTREAM"))
        .when(columns.agent, |el| el.child(free_text_cell(agent)))
        .when(columns.tasks, |el| el.child(head(width::TASKS, "TASKS")))
        .when(columns.context, |el| {
            el.child(head(width::CONTEXT, "CONTEXT"))
        })
        .child(head(width::HARNESS, "HARNESS"))
        .child(now_cell().child("NOW"))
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

/// What changed the detail column, for the log.
struct Trigger {
    control: &'static str,
    input: &'static str,
}

impl Trigger {
    fn of(control: &'static str, event: &ClickEvent) -> Self {
        let input = match event {
            ClickEvent::Keyboard(_) => "keyboard",
            _ => "click",
        };
        Self { control, input }
    }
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
        let meters = Palette::current(cx);
        let now = now_ms();
        let rows = self.table_rows(project, frame, cx);
        let ticking = (rows.iter()).any(|r| {
            r.agent
                .as_ref()
                .is_some_and(|a| a.turn_started_at.is_some())
        });
        self.retick_table(ticking, cx);
        let wide = self.props.details_hidden;
        let columns = Columns::fitting(!wide, self.props.page_width as f32);
        let selected = selected_index(
            rows.iter().map(|r| r.key.as_str()),
            self.table_selected.as_deref(),
        );
        let inspector = (!wide).then(|| match selected.and_then(|i| rows.get(i)) {
            Some(row) => self.render_detail(row, now, cx),
            None => self.render_empty_detail(cx),
        });
        let table = div()
            .id("table")
            .flex_1()
            .min_w_0()
            .overflow_scroll()
            .px(zpx(TABLE_PAD))
            .pt(zpx(8.0))
            .pb(zpx(6.0))
            .flex()
            .flex_col()
            .child(head_row(columns, self.props.table_rows, &t))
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
                        .flex_none()
                        .min_w(zpx(columns.least_width()))
                        .gap(zpx(GAP))
                        .typed(Type::Ui)
                        .when(Some(i) == selected && !wide, |el| {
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
                            free_text_cell(r.workstream.clone())
                                .text_color(t.ink)
                                .when(r.lead, |el| el.font_weight(FontWeight::SEMIBOLD)),
                        )
                        .when(columns.agent, |el| el.child(agent_cell(r, &t)))
                        .when(columns.tasks, |el| {
                            el.child(tasks_cell(agent.and_then(|a| a.tasks.as_ref()), meters, &t))
                        })
                        .when(columns.context, |el| {
                            el.child(context_cell(&r.key, agent.and_then(|a| a.context), meters))
                        })
                        .child(harness_cell(r, &t))
                        .child(
                            mono(now_cell())
                                .text_color(t.ink_dim)
                                .child(r.now().unwrap_or_default().to_string()),
                        ),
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

    /// The detail column with no row to show: it stays open rather than vanishing with the rows.
    fn render_empty_detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        div()
            .id("table-detail")
            .w(zpx(width::DETAIL))
            .flex_none()
            .border_l_1()
            .border_color(t.edge)
            .bg(t.panel)
            .p(zpx(18.0))
            .text_color(t.ink_dim)
            .child("No agent selected")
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
        let close = cx.listener(|board, event: &ClickEvent, _, cx| {
            board.set_details_hidden(true, Trigger::of("close button", event), cx)
        });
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
                    .children(detail(
                        "HARNESS",
                        harness_line(row).map(|line| {
                            div()
                                .flex()
                                .items_center()
                                .gap(zpx(6.0))
                                .children(agent.and_then(|a| a.brand).map(|b| mark(b, Size::Sm)))
                                .child(mono_text(line))
                        }),
                        &t,
                    ))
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
        let option = |id: &'static str,
                      glyph: Key,
                      name: &'static str,
                      this: TableRows,
                      cx: &mut Context<Self>| {
            tracked(
                id,
                segment(id, by == this, cx)
                    .tooltip(tip(name))
                    .on_click(cx.listener(move |board, _: &ClickEvent, _, cx| {
                        board.props.table_rows = this;
                        let _ = board.nav.update(cx, |n, _| {
                            n.state.table_rows = this;
                            n.save();
                        });
                        cx.notify();
                    }))
                    .child(icon(glyph, Size::Sm)),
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
                        Key::Branch,
                        "Workstreams",
                        TableRows::Workstreams,
                        cx,
                    ))
                    .child(option(
                        "table-rows-agents",
                        Key::Agents,
                        "Agents",
                        TableRows::Agents,
                        cx,
                    )),
            )
            .child(
                bordered(cx).child(tracked(
                    "table-details",
                    segment("table-details", open, cx)
                        .gap(zpx(6.0))
                        .on_click(cx.listener(|board, event: &ClickEvent, _, cx| {
                            let hidden = !board.props.details_hidden;
                            board.set_details_hidden(hidden, Trigger::of("toggle", event), cx)
                        }))
                        .child(icon(Key::Panels, Size::Xs))
                        .child("Details"),
                )),
            )
            .into_any_element()
    }

    fn set_details_hidden(&mut self, hidden: bool, by: Trigger, cx: &mut Context<Self>) {
        log::info!(
            "table details {} by {} {}",
            if hidden { "closed" } else { "opened" },
            by.control,
            by.input
        );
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
        assert!(whole_segments(&tasks(3, 12, None)));
        assert!(!whole_segments(&tasks(3, 13, None)));
        assert!(!whole_segments(&tasks(0, 0, None)));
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
    }

    #[test]
    fn selection_survives_rows_regrouping_and_never_empties_the_detail() {
        let keys = ["a", "b", "c"];
        let at = |sel| selected_index(keys.iter().copied(), sel);
        assert_eq!(at(Some("c")), Some(2));
        assert_eq!(
            at(Some("gone")),
            Some(0),
            "a vanished row falls back to the first"
        );
        assert_eq!(at(None), Some(0));
        assert_eq!(
            selected_index(std::iter::empty(), Some("c")),
            None,
            "no rows: nothing to show, but the column is still drawn"
        );
    }

    #[test]
    fn a_narrow_page_drops_tasks_then_context_then_agent_but_keeps_now() {
        use width::*;
        let all = Columns::fitting(false, 2560.0);
        assert_eq!(all, Columns::ALL);
        let fixed = STATE + TIME + 2.0 * FREE_MIN + TASKS + CONTEXT + HARNESS + NOW_MIN;
        assert_eq!(all.least_width(), fixed + 7.0 * GAP + ROW_PAD * 2.0);
        let page = |c: Columns, details: bool| {
            c.least_width() + TABLE_PAD * 2.0 + if details { DETAIL + 1.0 } else { 0.0 }
        };
        let no_tasks = Columns {
            tasks: false,
            ..all
        };
        let neither = Columns {
            context: false,
            ..no_tasks
        };
        let fewest = Columns {
            agent: false,
            ..neither
        };
        for details in [false, true] {
            let fit = |w: f32| Columns::fitting(details, w);
            assert_eq!(fit(page(all, details)), all, "just fits");
            assert_eq!(fit(page(all, details) - 1.0), no_tasks);
            assert_eq!(fit(page(no_tasks, details) - 1.0), neither);
            assert_eq!(fit(page(neither, details) - 1.0), fewest);
            assert_eq!(fit(100.0), fewest, "the last resort scrolls");
        }
        assert!(
            fewest.least_widths().ends_with(&[HARNESS, NOW_MIN]),
            "Harness and Now always show"
        );
        assert!(
            fewest.least_width() + TABLE_PAD * 2.0 + DETAIL + 1.0 <= 864.0,
            "the 1180px window's board fits Now beside Details"
        );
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
