//! The diff as a gpui `list`: line numbers, a sign, `codeView.ts`'s changed-line (11%) and
//! changed-word (26%) tints over each side's syntax colours, and caller views under lines.

#[cfg(any(debug_assertions, feature = "drive-bridge"))]
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::rc::Rc;

use crate::scale::zpx;
#[cfg(any(debug_assertions, feature = "drive-bridge"))]
use gpui::canvas;
use gpui::{
    AnyElement, AnyView, App, Bounds, Context, Div, ElementId, EntityId, FocusHandle, FontWeight,
    HighlightStyle, Hsla, InteractiveElement as _, IntoElement, ListAlignment, ListOffset,
    ListState, MouseButton, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, Window, combine_highlights, div,
    list, prelude::FluentBuilder as _, transparent_black,
};
use gpui_component::highlighter::SyntaxHighlighter;
use gpui_component::{ActiveTheme as _, Rope};
use serde_json::{Value, json};

use super::model::{self, Diff, Kind, Line, Row, Side, SplitRow};
use crate::cursor;
use crate::editor::language_for_path;
use crate::fonts;
use crate::theme::{Ground, Tokens, tokens};
use crate::track::tracked_with;
use crate::type_scale::{Type, Typed as _};

/// GPUI text has no tab stops, so tabs become spaces to the next one.
const TAB: usize = 4;
const GUTTER: f32 = 16.;
const BAR: f32 = 2.;
const GROUP: &str = "diff-line";
const LINE_HINT: Pixels = gpui::px(18.);
const SCROLL_MARGIN: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Unified,
    Split,
}

/// Called with the side and 1-based line whose gutter "+" was clicked.
pub type OnAdd = Rc<dyn Fn(Side, u32, &mut Window, &mut App)>;

pub type OnPick = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Line(Side, u32),
    Collapsed(u32),
}

#[derive(Clone, Copy)]
struct Cursor {
    row: usize,
    side: Side,
}

enum Rows {
    Unified(Vec<Row>),
    Split(Vec<SplitRow>),
}

impl Rows {
    fn len(&self) -> usize {
        match self {
            Self::Unified(rows) => rows.len(),
            Self::Split(rows) => rows.len(),
        }
    }
}

/// One side's highlighter over its untouched text, and where each line starts in it.
struct Syntax {
    highlighter: SyntaxHighlighter,
    starts: Vec<usize>,
}

pub struct DiffView {
    diff: Diff,
    language: Option<&'static str>,
    syntax: [Option<Syntax>; 2],
    mode: Mode,
    ground: Ground,
    expanded: BTreeSet<u32>,
    rows: Rows,
    list: ListState,
    on_add: Option<OnAdd>,
    on_pick: Option<OnPick>,
    cursor: Option<Cursor>,
    paint: Option<bool>,
    /// Per side, the last line offered a "+": the server anchors to `str::lines()`, which has no
    /// empty line after a final newline.
    commentable: [u32; 2],
    blocks: Vec<(Side, u32, AnyView)>,
    /// Row index to the blocks under it, each at its clamped line.
    placed: BTreeMap<usize, Vec<(Side, u32, AnyView)>>,
    kept: Option<(Side, u32, FocusHandle)>,
    /// Row indices the last frame painted, recorded in prepaint.
    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
    painted: Rc<RefCell<BTreeSet<usize>>>,
}

/// Precomputed diff plus tree-sitter syntax parses built off the UI thread via [`prepare`].
pub struct PreparedDiff {
    pub diff: Diff,
    language: Option<&'static str>,
    syntax: [Option<Syntax>; 2],
    commentable: [u32; 2],
}

/// Computes the diff and both sides' tree-sitter syntax parses; call on a background executor.
pub fn prepare(original: &str, modified: &str, path: Option<&str>) -> PreparedDiff {
    let language = path.and_then(language_for_path);
    PreparedDiff {
        diff: model::diff(original, modified),
        language,
        syntax: [syntax(language, original), syntax(language, modified)],
        commentable: commentable(original, modified),
    }
}

impl DiffView {
    pub fn new(
        original: &str,
        modified: &str,
        path: Option<&str>,
        mode: Mode,
        ground: Ground,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_diff(
            model::diff(original, modified),
            original,
            modified,
            path,
            mode,
            ground,
            cx,
        )
    }

    /// Builds a `DiffView` from a [`PreparedDiff`] computed off the UI thread (zero tree-sitter
    /// parsing on the UI thread).
    pub fn from_prepared(
        prepared: PreparedDiff,
        mode: Mode,
        ground: Ground,
        _: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            diff: prepared.diff,
            language: prepared.language,
            syntax: prepared.syntax,
            mode,
            ground,
            expanded: BTreeSet::new(),
            rows: Rows::Unified(Vec::new()),
            list: ListState::new(0, ListAlignment::Top, gpui::px(200.)),
            on_add: None,
            on_pick: None,
            cursor: None,
            paint: None,
            commentable: prepared.commentable,
            blocks: Vec::new(),
            placed: BTreeMap::new(),
            kept: None,
            #[cfg(any(debug_assertions, feature = "drive-bridge"))]
            painted: Rc::default(),
        };
        this.rebuild(true);
        this
    }

    /// `new` over a `diff(original, modified)` built off the UI thread.
    pub fn with_diff(
        diff: Diff,
        original: &str,
        modified: &str,
        path: Option<&str>,
        mode: Mode,
        ground: Ground,
        cx: &mut Context<Self>,
    ) -> Self {
        let language = path.and_then(language_for_path);
        let prepared = PreparedDiff {
            diff,
            language,
            syntax: [syntax(language, original), syntax(language, modified)],
            commentable: commentable(original, modified),
        };
        Self::from_prepared(prepared, mode, ground, cx)
    }

    pub fn diff(&self) -> &Diff {
        &self.diff
    }

    /// The mode painted: unified whenever one side is empty.
    pub fn mode(&self) -> Mode {
        if self.diff.one_sided() {
            Mode::Unified
        } else {
            self.mode
        }
    }

    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        let shown = self.mode();
        self.mode = mode;
        if self.mode() != shown {
            self.rebuild(true);
            cx.notify();
        }
    }

    /// Replaces the diff and syntax parses with a [`PreparedDiff`] built off the UI thread.
    pub fn set_prepared(&mut self, prepared: PreparedDiff, cx: &mut Context<Self>) {
        self.diff = prepared.diff;
        self.language = prepared.language;
        self.syntax = prepared.syntax;
        self.commentable = prepared.commentable;
        self.expanded.clear();
        self.rebuild(false);
        cx.notify();
    }

    /// New text for the same file, with its `diff(original, modified)`; collapsed ids restart.
    pub fn set_diff(&mut self, diff: Diff, original: &str, modified: &str, cx: &mut Context<Self>) {
        let prepared = PreparedDiff {
            diff,
            language: self.language,
            syntax: [
                syntax(self.language, original),
                syntax(self.language, modified),
            ],
            commentable: commentable(original, modified),
        };
        self.set_prepared(prepared, cx);
    }

    pub fn set_on_add(&mut self, on_add: Option<OnAdd>, cx: &mut Context<Self>) {
        self.on_add = on_add;
        cx.notify();
    }

    pub fn set_on_pick(&mut self, on_pick: OnPick) {
        self.on_pick = Some(on_pick);
    }

    pub fn paint_cursor(&mut self, focused: Option<bool>) {
        self.paint = focused;
    }

    pub fn cursor_row(&self) -> Option<usize> {
        self.cursor.map(|c| c.row)
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn spot(&self) -> Option<Spot> {
        self.cursor.and_then(|c| self.spot_at(c))
    }

    fn spot_at(&self, c: Cursor) -> Option<Spot> {
        match &self.rows {
            Rows::Unified(rows) => match rows.get(c.row)? {
                Row::Line(l) if l.kind == Kind::Removed => l.old.map(|n| (Side::Original, n)),
                Row::Line(l) => l.new.map(|n| (Side::Modified, n)),
                Row::Collapsed { id, .. } => return Some(Spot::Collapsed(*id)),
            },
            Rows::Split(rows) => match rows.get(c.row)? {
                SplitRow::Pair(p) => {
                    let old = p.left.as_ref().and_then(|l| l.old);
                    let new = p.right.as_ref().and_then(|l| l.new);
                    let old = old.map(|n| (Side::Original, n));
                    let new = new.map(|n| (Side::Modified, n));
                    match c.side {
                        Side::Original => old.or(new),
                        Side::Modified => new.or(old),
                    }
                }
                SplitRow::Collapsed { id, .. } => return Some(Spot::Collapsed(*id)),
            },
        }
        .map(|(side, n)| Spot::Line(side, n))
    }

    pub fn takes_comment(&self, side: Side, line: u32) -> bool {
        (1..=self.commentable[side_ix(side)]).contains(&line)
    }

    pub fn set_cursor(&mut self, row: usize, cx: &mut Context<Self>) {
        let side = self.cursor.map_or(Side::Modified, |c| c.side);
        self.cursor = (self.rows.len() > 0).then(|| Cursor {
            row: row.min(self.rows.len() - 1),
            side,
        });
        cx.notify();
    }

    pub fn set_cursor_at(&mut self, side: Side, line: u32, cx: &mut Context<Self>) {
        if let Some(row) = self.row_of(side, line) {
            self.cursor = Some(Cursor { row, side });
            cx.notify();
        }
    }

    pub fn cross(&mut self, side: Side, cx: &mut Context<Self>) -> bool {
        let (Rows::Split(rows), Some(c)) = (&self.rows, self.cursor) else {
            return false;
        };
        if matches!(self.spot(), Some(Spot::Line(on, _)) if on == side)
            || (c.side == side && matches!(self.spot(), Some(Spot::Collapsed(_))))
        {
            return false;
        }
        let has = |ix: &usize| {
            matches!(rows.get(*ix), Some(SplitRow::Pair(p)) if match side {
                Side::Original => p.left.is_some(),
                Side::Modified => p.right.is_some(),
            })
        };
        let near = match self.spot() {
            Some(Spot::Collapsed(_)) => Some(c.row),
            _ => (0..rows.len())
                .flat_map(|d| [c.row.checked_sub(d), c.row.checked_add(d)])
                .flatten()
                .find(has),
        };
        if let Some(row) = near {
            self.cursor = Some(Cursor { row, side });
            cx.notify();
        }
        near.is_some()
    }

    fn changed_row(&self, ix: usize) -> bool {
        match &self.rows {
            Rows::Unified(rows) => {
                matches!(rows.get(ix), Some(Row::Line(l)) if l.kind != Kind::Context)
            }
            Rows::Split(rows) => matches!(rows.get(ix), Some(SplitRow::Pair(p))
                if [&p.left, &p.right].into_iter().flatten().any(|l| l.kind != Kind::Context)),
        }
    }

    fn starts_change(&self, ix: usize) -> bool {
        self.changed_row(ix) && !ix.checked_sub(1).is_some_and(|ix| self.changed_row(ix))
    }

    pub fn change(&self, from: Option<usize>, forward: bool) -> Option<usize> {
        let n = self.rows.len();
        match forward {
            true => (from.map_or(0, |ix| ix + 1)..n).find(|ix| self.starts_change(*ix)),
            false => (0..from.unwrap_or(n))
                .rev()
                .find(|ix| self.starts_change(*ix)),
        }
    }

    pub fn blocks_under(&self, row: usize) -> Vec<EntityId> {
        let side = self.cursor.map_or(Side::Modified, |c| c.side);
        let blocks = self.placed.get(&row).into_iter().flatten();
        let split = matches!(self.rows, Rows::Split(_));
        let (near, far): (Vec<_>, Vec<_>) = blocks.partition(|(on, _, _)| !split || *on == side);
        near.into_iter()
            .chain(far)
            .map(|(_, _, view)| view.entity_id())
            .collect()
    }

    pub fn rows_with_blocks(&self) -> impl DoubleEndedIterator<Item = usize> + '_ {
        self.placed.keys().copied()
    }

    pub fn cursor_in_view(&self) -> bool {
        let view = self.list.viewport_bounds();
        self.cursor
            .and_then(|c| self.list.bounds_for_item(c.row))
            .is_some_and(|b| b.bottom() > view.top() && b.top() < view.bottom())
    }

    pub fn reveal(&self) {
        if let Some(c) = self.cursor {
            cursor::reveal(&self.list, c.row, SCROLL_MARGIN);
        }
    }

    pub fn bring_into_view(&self, item: Bounds<Pixels>) {
        cursor::bring_into_view(&self.list, item);
    }

    pub fn page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let to = cursor::page(&self.list, forward, self.cursor_row().unwrap_or(0));
        self.set_cursor(to, cx);
    }

    pub fn keep_drawn(&mut self, block: Option<(Side, u32, FocusHandle)>) {
        if self.kept != block {
            self.hold(false);
            self.kept = block;
            self.hold(true);
        }
    }

    fn hold(&self, on: bool) {
        let row = self.kept.as_ref().and_then(|(side, line, handle)| {
            let holds = |(s, l, _): &(Side, u32, AnyView)| s == side && l == line;
            (self.placed.iter())
                .find(|(_, blocks)| blocks.iter().any(holds))
                .map(|(row, _)| (*row, handle.clone()))
        });
        if let Some((row, handle)) = row {
            let top = self.list.logical_scroll_top();
            self.list
                .splice_focusable(row..row + 1, [on.then_some(handle)]);
            self.list.scroll_to(top);
            // WHY: a spliced item has no height until painted, which would misplace a page turn.
            let _ = self.list.clone().with_uniform_item_height(LINE_HINT);
        }
    }

    /// Each view goes under its side's line, clamped to the side; one on a collapsed line opens it.
    pub fn set_blocks(&mut self, blocks: Vec<(Side, u32, AnyView)>, cx: &mut Context<Self>) {
        self.blocks = blocks;
        self.rebuild(false);
        cx.notify();
    }

    /// Puts the row showing this side's line at the top, opening its region first.
    pub fn scroll_to(&mut self, side: Side, line: u32, cx: &mut Context<Self>) {
        let line = self.clamp(side, line);
        if let Some(id) = self.diff.region_of(side, line)
            && self.expanded.insert(id)
        {
            self.rebuild(false);
        }
        if let Some(ix) = self.row_of(side, line) {
            self.list.scroll_to(ListOffset {
                item_ix: ix,
                offset_in_item: gpui::px(0.),
            });
        }
        cx.notify();
    }

    /// Mode, row count, opened regions, placed blocks and the rows the last frame painted.
    pub fn dump(&self) -> Value {
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        let rows: Vec<Value> = {
            let painted = self.painted.borrow();
            match &self.rows {
                Rows::Unified(rows) => painted
                    .iter()
                    .filter_map(|&ix| Some(row_json(ix, rows.get(ix)?)))
                    .collect(),
                Rows::Split(rows) => painted
                    .iter()
                    .filter_map(|&ix| Some(split_json(ix, rows.get(ix)?)))
                    .collect(),
            }
        };
        #[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
        let rows: Vec<Value> = Vec::new();
        let blocks: Vec<Value> = self
            .placed
            .iter()
            .flat_map(|(ix, blocks)| {
                blocks.iter().map(move |(side, line, _)| {
                    json!({ "row": ix, "side": side_name(*side), "line": line })
                })
            })
            .collect();
        json!({
            "mode": match self.mode() {
                Mode::Unified => "unified",
                Mode::Split => "split",
            },
            "rows": self.rows.len(),
            "cursor": self.cursor.map(|c| json!({
                "row": c.row,
                "at": match self.spot_at(c) {
                    Some(Spot::Line(side, line)) => format!("{}:{line}", side_tag(side)),
                    Some(Spot::Collapsed(id)) => format!("collapsed:{id}"),
                    None => String::new(),
                },
            })),
            "expanded": self.expanded,
            "painted": rows,
            "blocks": blocks,
        })
    }

    pub fn expand(&mut self, id: u32, cx: &mut Context<Self>) {
        if self.expanded.insert(id) {
            self.rebuild(false);
            cx.notify();
        }
    }

    fn clamp(&self, side: Side, line: u32) -> u32 {
        line.clamp(1, self.diff.line_count(side).max(1))
    }

    /// Rebuilds the rows, splicing only what changed into the list so the scroll position holds.
    fn rebuild(&mut self, reset: bool) {
        self.hold(false);
        let held = self.cursor.zip(self.spot());
        let opened: Vec<u32> = self
            .blocks
            .iter()
            .filter_map(|(side, line, _)| self.diff.region_of(*side, self.clamp(*side, *line)))
            .collect();
        self.expanded.extend(opened);
        let rows = match self.mode() {
            Mode::Unified => Rows::Unified(self.diff.unified(&self.expanded)),
            Mode::Split => Rows::Split(self.diff.split(&self.expanded)),
        };
        let splice = match (&self.rows, &rows) {
            (Rows::Unified(a), Rows::Unified(b)) if !reset => Some(changed(a, b)),
            (Rows::Split(a), Rows::Split(b)) if !reset => Some(changed(a, b)),
            _ => None,
        };
        match splice {
            Some((range, 0)) if range.is_empty() => {}
            Some((range, count)) => {
                self.list.splice(range, count);
                // WHY: a spliced item has no height until painted, which would misplace a page turn.
                let _ = self.list.clone().with_uniform_item_height(LINE_HINT);
            }
            None => self.list.reset_with_uniform_height(rows.len(), LINE_HINT),
        }
        self.rows = rows;
        self.cursor = held
            .and_then(|(c, spot)| match spot {
                Spot::Line(side, line) => self
                    .row_of(side, self.clamp(side, line))
                    .map(|row| Cursor { row, side }),
                Spot::Collapsed(_) => Some(c),
            })
            .filter(|_| self.rows.len() > 0)
            .map(|c| Cursor {
                row: c.row.min(self.rows.len() - 1),
                ..c
            });
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        self.painted.borrow_mut().clear();
        self.place();
        self.hold(true);
    }

    fn place(&mut self) {
        let index = self.index();
        let placed = self
            .blocks
            .iter()
            .filter_map(|(side, line, view)| {
                let line = self.clamp(*side, *line);
                // A side with no lines has no row: its blocks go under the first.
                let row = nearest(&index[side_ix(*side)], line as usize)
                    .or((self.rows.len() > 0).then_some(0))?;
                Some((row, (*side, line, view.clone())))
            })
            .fold(
                BTreeMap::<usize, Vec<(Side, u32, AnyView)>>::new(),
                |mut placed, (row, block)| {
                    placed.entry(row).or_default().push(block);
                    placed
                },
            );
        let key = |m: &BTreeMap<usize, Vec<(Side, u32, AnyView)>>, ix: &usize| {
            m.get(ix).map(|blocks| {
                blocks
                    .iter()
                    .map(|(side, line, view)| (*side, *line, view.entity_id()))
                    .collect::<Vec<_>>()
            })
        };
        let moved: BTreeSet<usize> = self
            .placed
            .keys()
            .chain(placed.keys())
            .filter(|ix| key(&self.placed, ix) != key(&placed, ix))
            .copied()
            .collect();
        for ix in moved.into_iter().filter(|&ix| ix < self.rows.len()) {
            self.list.remeasure_items(ix..ix + 1);
        }
        self.placed = placed;
    }

    /// For each side, line number to the row showing it.
    fn index(&self) -> [Vec<Option<usize>>; 2] {
        let mut at = [
            vec![None; self.diff.line_count(Side::Original) as usize + 1],
            vec![None; self.diff.line_count(Side::Modified) as usize + 1],
        ];
        let mut put = |side: Side, line: Option<u32>, ix: usize| {
            if let Some(slot) = line.and_then(|n| at[side_ix(side)].get_mut(n as usize)) {
                *slot = Some(ix);
            }
        };
        match &self.rows {
            Rows::Unified(rows) => {
                for (ix, row) in rows.iter().enumerate() {
                    if let Row::Line(l) = row {
                        put(Side::Original, l.old, ix);
                        put(Side::Modified, l.new, ix);
                    }
                }
            }
            Rows::Split(rows) => {
                for (ix, row) in rows.iter().enumerate() {
                    if let SplitRow::Pair(p) = row {
                        put(Side::Original, p.left.as_ref().and_then(|l| l.old), ix);
                        put(Side::Modified, p.right.as_ref().and_then(|l| l.new), ix);
                    }
                }
            }
        }
        at
    }

    fn row_of(&self, side: Side, line: u32) -> Option<usize> {
        nearest(&self.index()[side_ix(side)], line as usize)
    }

    fn row(&self, ix: usize, cx: &Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let blocks = self.placed.get(&ix);
        let under = |side: Option<Side>, indent: f32| {
            div()
                .pl(zpx(indent))
                .typed(Type::Meta)
                .font_family(fonts::SANS)
                .children(
                    blocks
                        .into_iter()
                        .flatten()
                        .filter(move |(s, _, _)| side.is_none_or(|side| side == *s))
                        .map(|(_, _, view)| view.clone()),
                )
        };
        let body = match &self.rows {
            Rows::Unified(rows) => match rows.get(ix) {
                Some(Row::Line(line)) => {
                    let (side, n) = match line.kind {
                        Kind::Removed => (Side::Original, line.old),
                        _ => (Side::Modified, line.new),
                    };
                    // `unifiedMergeView` numbers the modified side only.
                    let width = self.number_width(Side::Modified);
                    let numbers = [(line.new, width)];
                    div()
                        .flex()
                        .flex_col()
                        .child(self.cell(ix, line, side, n.unwrap_or(0), &numbers, cx))
                        .child(under(None, width + self.gutter()))
                }
                Some(Row::Collapsed { id, count }) => self.collapsed(ix, *id, *count, &t, cx),
                None => div(),
            },
            Rows::Split(rows) => match rows.get(ix) {
                Some(SplitRow::Pair(pair)) => {
                    let half = |line: &Option<Line>, side: Side| {
                        let width = self.number_width(side);
                        let column = div().flex_1().min_w_0().flex().flex_col();
                        match line {
                            Some(line) => {
                                let n = match side {
                                    Side::Original => line.old,
                                    Side::Modified => line.new,
                                };
                                column
                                    .child(self.cell(
                                        ix,
                                        line,
                                        side,
                                        n.unwrap_or(0),
                                        &[(n, width)],
                                        cx,
                                    ))
                                    .child(under(Some(side), width + self.gutter()))
                            }
                            None => column.child(div().flex_1().min_h(Type::Meta.line_height())),
                        }
                    };
                    div()
                        .flex()
                        .flex_row()
                        .w_full()
                        .child(half(&pair.left, Side::Original))
                        .child(div().flex_none().w(zpx(1.)).bg(t.edge))
                        .child(half(&pair.right, Side::Modified))
                }
                Some(SplitRow::Collapsed { id, count }) => self.collapsed(ix, *id, *count, &t, cx),
                None => div(),
            },
        };
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        let body = {
            let painted = self.painted.clone();
            body.relative().w_full().child(
                canvas(
                    move |bounds, window, _| {
                        if !bounds.intersect(&window.content_mask().bounds).is_empty() {
                            painted.borrow_mut().insert(ix);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        };
        #[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
        let body = body.relative().w_full();
        body.into_any_element()
    }

    /// `side` and `n` are what the add gutter reports and the tracked ids name.
    fn cell(
        &self,
        ix: usize,
        line: &Line,
        side: Side,
        n: u32,
        numbers: &[(Option<u32>, f32)],
        cx: &Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let unified = matches!(self.rows, Rows::Unified(_));
        let cursor = self.cursor_paint(ix, Some(side));
        let tag = side_tag(side);
        let (bg, mark, bar) = match line.kind {
            Kind::Added => (
                Some(t.ok.opacity(0.11)),
                t.ok.opacity(0.26),
                gpui::rgb(0x22bb22).into(),
            ),
            // A unified view's deleted chunk carries no word marks.
            Kind::Removed if unified => (
                Some(t.bad.opacity(0.11)),
                transparent_black(),
                gpui::rgb(0xee4433).into(),
            ),
            Kind::Removed => (
                Some(t.bad.opacity(0.11)),
                t.bad.opacity(0.26),
                gpui::rgb(0xee4433).into(),
            ),
            Kind::Context => (None, transparent_black(), transparent_black()),
        };
        let number_color = match cursor {
            Some(true) => t.ink,
            _ => t.ink_dim.opacity(0.7),
        };
        let numbers = numbers.iter().map(|(number, width)| {
            div()
                .flex_none()
                .w(zpx(*width))
                .pr(zpx(6.))
                .flex()
                .justify_end()
                .text_color(number_color)
                .child(number.map(|n| n.to_string()).unwrap_or_default())
        });
        let (accent, accent_ink) = (t.accent, t.accent_ink);
        let offered = self.takes_comment(side, n);
        let add = self.on_add.clone().map(|on_add| {
            if !offered {
                return div().flex_none().w(zpx(GUTTER)).into_any_element();
            }
            tracked_with(
                || format!("diff-add:{tag}:{n}"),
                div()
                    .id(ElementId::NamedInteger(
                        format!("diff-add-{tag}").into(),
                        n.into(),
                    ))
                    .relative()
                    .flex_none()
                    .w(zpx(GUTTER))
                    .flex()
                    .justify_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .size(zpx(14.))
                            .rounded(zpx(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(transparent_black())
                            .group_hover(GROUP, move |s| s.bg(accent).text_color(accent_ink))
                            .child("+"),
                    )
                    .on_click(move |_, window, cx| on_add(side, n, window, cx)),
            )
            .into_any_element()
        });
        let (text, highlights) = self.styled(line, side, n, mark, cx);
        tracked_with(
            || format!("diff-line:{tag}:{n}"),
            div()
                .relative()
                .group(GROUP)
                .flex()
                .flex_row()
                .w_full()
                .min_h(Type::Meta.line_height())
                .on_mouse_down(MouseButton::Left, self.pick(ix, Some(side), cx))
                .children(
                    cursor
                        .filter(|on| *on)
                        .map(|_| div().absolute().inset_0().bg(t.cursor.wash)),
                )
                .children(cursor.map(|on| cursor::bar(on, &t)))
                .children(numbers)
                .children(add)
                .child(div().flex_none().w(zpx(BAR)).bg(bar))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .pl(zpx(6.))
                        .when_some(bg, |d, bg| d.bg(bg))
                        .child(StyledText::new(text).with_highlights(highlights)),
                ),
        )
    }

    fn cursor_paint(&self, ix: usize, side: Option<Side>) -> Option<bool> {
        let cursor = self.cursor.filter(|c| c.row == ix)?;
        let here = match (self.spot_at(cursor)?, side) {
            (Spot::Line(on, _), Some(side)) => on == side,
            (Spot::Collapsed(_), None) => true,
            _ => false,
        };
        self.paint.filter(|_| here)
    }

    fn pick(
        &self,
        ix: usize,
        side: Option<Side>,
        cx: &Context<Self>,
    ) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static {
        let (on_pick, view) = (self.on_pick.clone(), cx.weak_entity());
        move |_, window, cx| {
            let Some(on_pick) = &on_pick else {
                return;
            };
            let _ = view.update(cx, |this, cx| {
                let side = side
                    .or(this.cursor.map(|c| c.side))
                    .unwrap_or(Side::Modified);
                this.cursor = Some(Cursor { row: ix, side });
                cx.notify();
            });
            on_pick(window, cx);
        }
    }

    fn collapsed(&self, ix: usize, id: u32, count: u32, t: &Tokens, cx: &Context<Self>) -> Div {
        let (edge, ink) = (t.edge, t.ink);
        let cursor = self.cursor_paint(ix, None);
        let row = div()
            .id(("diff-expand", id as usize))
            .relative()
            .w_full()
            .py(zpx(4.))
            .pl(zpx(12.))
            .bg(t.fill(self.ground))
            .border_t_1()
            .border_b_1()
            .border_color(t.edge)
            .text_color(t.ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(edge).text_color(ink))
            .when(cursor == Some(true), |d| d.text_color(ink))
            .on_mouse_down(MouseButton::Left, self.pick(ix, None, cx))
            .children(cursor.map(|on| cursor::bar(on, t)))
            .child(format!("{count} unchanged lines"))
            .on_click(cx.listener(move |this, _, _, cx| this.expand(id, cx)));
        div().child(tracked_with(|| format!("diff-expand:{id}"), row))
    }

    fn styled(
        &self,
        line: &Line,
        side: Side,
        n: u32,
        mark: Hsla,
        cx: &App,
    ) -> (SharedString, Vec<(Range<usize>, HighlightStyle)>) {
        let theme = &cx.theme().highlight_theme;
        let syntax = self.syntax[side_ix(side)]
            .as_ref()
            .and_then(|s| {
                let start = *s.starts.get((n as usize).checked_sub(1)?)?;
                let range = start..start + line.text.len();
                Some(
                    s.highlighter
                        .styles(&range, theme.as_ref())
                        .into_iter()
                        .map(|(r, style)| (r.start - start..r.end - start, style))
                        .collect::<Vec<_>>(),
                )
            })
            .unwrap_or_default();
        let words = line.words.iter().map(|r| {
            let style = HighlightStyle {
                background_color: Some(mark),
                ..Default::default()
            };
            (r.clone(), style)
        });
        let highlights: Vec<_> = combine_highlights(syntax, words).collect();
        expand_tabs(&line.text, highlights)
    }

    /// CSS px, as `gutter`.
    fn number_width(&self, side: Side) -> f32 {
        let digits = self.diff.line_count(side).max(1).ilog10() + 1;
        14. + 7. * digits as f32
    }

    fn gutter(&self) -> f32 {
        BAR + if self.on_add.is_some() { GUTTER } else { 0. }
    }
}

impl Render for DiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        {
            self.painted.borrow_mut().clear();
            crate::theme::note_diff_paint(
                tokens(cx).ink,
                cx.theme()
                    .highlight_theme
                    .style("keyword")
                    .and_then(|s| s.color),
                cx,
            );
        }
        let view = cx.weak_entity();
        div()
            .size_full()
            .typed(Type::Meta)
            .tabular()
            .text_color(tokens(cx).ink)
            .child(
                list(self.list.clone(), move |ix, _, cx| {
                    view.update(cx, |this, cx| this.row(ix, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .size_full()
                // CodeMirror's `.cm-content` padding.
                .py(zpx(4.)),
            )
    }
}

fn commentable(original: &str, modified: &str) -> [u32; 2] {
    [
        original.lines().count() as u32,
        modified.lines().count() as u32,
    ]
}

fn syntax(language: Option<&str>, text: &str) -> Option<Syntax> {
    let mut highlighter = SyntaxHighlighter::new(language?);
    highlighter.update(None, &Rope::from_str(text), None);
    Some(Syntax {
        highlighter,
        starts: model::line_ranges(text)
            .into_iter()
            .map(|r| r.start)
            .collect(),
    })
}

/// The changed span of two row lists, as `ListState::splice` takes it.
fn changed<T: PartialEq>(old: &[T], new: &[T]) -> (Range<usize>, usize) {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let room = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    (prefix..old.len() - suffix, new.len() - prefix - suffix)
}

/// The row for `line`, or for the nearest line with one, the earlier on a tie.
fn nearest(at: &[Option<usize>], line: usize) -> Option<usize> {
    (0..at.len())
        .flat_map(|d| [line.checked_sub(d), line.checked_add(d)])
        .flatten()
        .find_map(|n| at.get(n).copied().flatten())
}

fn expand_tabs(
    text: &str,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
) -> (SharedString, Vec<(Range<usize>, HighlightStyle)>) {
    if !text.contains('\t') {
        return (SharedString::from(text.to_owned()), highlights);
    }
    let mut out = String::with_capacity(text.len() + TAB * 2);
    let mut at = vec![0; text.len() + 1];
    let mut column = 0;
    for (i, c) in text.char_indices() {
        at[i] = out.len();
        if c == '\t' {
            let n = TAB - column % TAB;
            out.extend(std::iter::repeat_n(' ', n));
            column += n;
        } else {
            out.push(c);
            column += 1;
        }
    }
    at[text.len()] = out.len();
    let highlights = highlights
        .into_iter()
        .map(|(r, style)| (at[r.start]..at[r.end], style))
        .collect();
    (out.into(), highlights)
}

fn side_ix(side: Side) -> usize {
    match side {
        Side::Original => 0,
        Side::Modified => 1,
    }
}

fn side_tag(side: Side) -> &'static str {
    match side {
        Side::Original => "o",
        Side::Modified => "m",
    }
}

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Original => "original",
        Side::Modified => "modified",
    }
}

fn line_json(line: &Line) -> Value {
    let kind = match line.kind {
        Kind::Context => "context",
        Kind::Added => "added",
        Kind::Removed => "removed",
    };
    let words: Vec<[usize; 2]> = line.words.iter().map(|r| [r.start, r.end]).collect();
    json!({ "kind": kind, "old": line.old, "new": line.new, "text": line.text, "words": words })
}

/// A row at `ix` as `dump` lists it, so E2E can compare paint with its own `diff`.
pub fn row_json(ix: usize, row: &Row) -> Value {
    match row {
        Row::Line(line) => {
            let mut v = line_json(line);
            v["ix"] = json!(ix);
            v
        }
        Row::Collapsed { id, count } => json!({ "ix": ix, "collapsed": id, "count": count }),
    }
}

pub fn split_json(ix: usize, row: &SplitRow) -> Value {
    match row {
        SplitRow::Pair(pair) => json!({
            "ix": ix,
            "left": pair.left.as_ref().map(line_json),
            "right": pair.right.as_ref().map(line_json),
        }),
        SplitRow::Collapsed { id, count } => json!({ "ix": ix, "collapsed": id, "count": count }),
    }
}
