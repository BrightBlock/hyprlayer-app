//! The diff as a gpui `list`: line numbers, a sign, `codeView.ts`'s changed-line (11%) and
//! changed-word (26%) tints over each side's syntax colours, and caller views under lines.

#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::rc::Rc;

use crate::scale::zpx;
#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
use gpui::canvas;
use gpui::{
    combine_highlights, div, list, prelude::FluentBuilder as _, transparent_black, AnyElement,
    AnyView, App, Context, Div, ElementId, FontWeight, HighlightStyle, Hsla,
    InteractiveElement as _, IntoElement, ListAlignment, ListOffset, ListState, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, StyledText, Window,
};
use gpui_component::highlighter::SyntaxHighlighter;
use gpui_component::{ActiveTheme as _, Rope};
use serde_json::{json, Value};

use super::model::{self, Diff, Kind, Line, Row, Side, SplitRow};
use crate::editor::language_for_path;
use crate::fonts;
use crate::theme::{tokens, Tokens};
use crate::track::tracked_with;
use crate::type_scale::{Type, Typed as _};

/// GPUI text has no tab stops, so tabs become spaces to the next one.
const TAB: usize = 4;
const GUTTER: f32 = 16.;
/// `@codemirror/merge`'s change gutter, which Tauri leaves at its light-theme colours.
const BAR: f32 = 2.;
const GROUP: &str = "diff-line";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Unified,
    Split,
}

/// Called with the side and 1-based line whose gutter "+" was clicked.
pub type OnAdd = Rc<dyn Fn(Side, u32, &mut Window, &mut App)>;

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
    expanded: BTreeSet<u32>,
    rows: Rows,
    list: ListState,
    on_add: Option<OnAdd>,
    /// Per side, the last line offered a "+": the server anchors to `str::lines()`, which has no
    /// empty line after a final newline.
    commentable: [u32; 2],
    blocks: Vec<(Side, u32, AnyView)>,
    /// Row index to the blocks under it, each at its clamped line.
    placed: BTreeMap<usize, Vec<(Side, u32, AnyView)>>,
    /// Row indices the last frame painted, recorded in prepaint.
    #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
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
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_diff(
            model::diff(original, modified),
            original,
            modified,
            path,
            mode,
            cx,
        )
    }

    /// Builds a `DiffView` from a [`PreparedDiff`] computed off the UI thread (zero tree-sitter
    /// parsing on the UI thread).
    pub fn from_prepared(prepared: PreparedDiff, mode: Mode, _: &mut Context<Self>) -> Self {
        let mut this = Self {
            diff: prepared.diff,
            language: prepared.language,
            syntax: prepared.syntax,
            mode,
            expanded: BTreeSet::new(),
            rows: Rows::Unified(Vec::new()),
            list: ListState::new(0, ListAlignment::Top, gpui::px(200.)),
            on_add: None,
            commentable: prepared.commentable,
            blocks: Vec::new(),
            placed: BTreeMap::new(),
            #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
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
        cx: &mut Context<Self>,
    ) -> Self {
        let language = path.and_then(language_for_path);
        let prepared = PreparedDiff {
            diff,
            language,
            syntax: [syntax(language, original), syntax(language, modified)],
            commentable: commentable(original, modified),
        };
        Self::from_prepared(prepared, mode, cx)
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

    /// Each view goes under its side's line, clamped to the side; one on a collapsed line opens it.
    pub fn set_blocks(&mut self, blocks: Vec<(Side, u32, AnyView)>, cx: &mut Context<Self>) {
        self.blocks = blocks;
        self.rebuild(false);
        cx.notify();
    }

    /// Puts the row showing this side's line at the top, opening its region first.
    pub fn scroll_to(&mut self, side: Side, line: u32, cx: &mut Context<Self>) {
        let line = self.clamp(side, line);
        if let Some(id) = self.diff.region_of(side, line) {
            if self.expanded.insert(id) {
                self.rebuild(false);
            }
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
        #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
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
        #[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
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
            "expanded": self.expanded,
            "painted": rows,
            "blocks": blocks,
        })
    }

    fn expand(&mut self, id: u32, cx: &mut Context<Self>) {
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
            Some((range, count)) => self.list.splice(range, count),
            None => self.list.reset(rows.len()),
        }
        self.rows = rows;
        #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
        self.painted.borrow_mut().clear();
        self.place();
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
                        .child(self.cell(line, side, n.unwrap_or(0), &numbers, true, cx))
                        .child(under(None, width + self.gutter()))
                }
                Some(Row::Collapsed { id, count }) => self.collapsed(*id, *count, &t, cx),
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
                                        line,
                                        side,
                                        n.unwrap_or(0),
                                        &[(n, width)],
                                        false,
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
                Some(SplitRow::Collapsed { id, count }) => self.collapsed(*id, *count, &t, cx),
                None => div(),
            },
        };
        #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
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
        #[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
        let body = body.relative().w_full();
        body.into_any_element()
    }

    /// `side` and `n` are what the add gutter reports and the tracked ids name.
    fn cell(
        &self,
        line: &Line,
        side: Side,
        n: u32,
        numbers: &[(Option<u32>, f32)],
        unified: bool,
        cx: &App,
    ) -> Div {
        let t = tokens(cx);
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
        let number_color = t.ink_dim.opacity(0.7);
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
        // Tauri's unified view puts its comment gutter on the modified side only.
        let offered = n <= self.commentable[side_ix(side)] && !(unified && side == Side::Original);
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

    fn collapsed(&self, id: u32, count: u32, t: &Tokens, cx: &Context<Self>) -> Div {
        let (edge, ink) = (t.edge, t.ink);
        let row = div()
            .id(("diff-expand", id as usize))
            .relative()
            .w_full()
            .py(zpx(4.))
            .pl(zpx(12.))
            .bg(t.panel_2)
            .border_t_1()
            .border_b_1()
            .border_color(t.edge)
            .text_color(t.ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(edge).text_color(ink))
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
        #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
        self.painted.borrow_mut().clear();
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
