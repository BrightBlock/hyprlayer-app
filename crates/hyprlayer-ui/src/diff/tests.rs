//! Ways the diff could fail: `\r\n` left in a line or not splitting it, a lone `\r` splitting one, a missing
//! final newline hidden, an empty side shown as one empty line, identical sides shown as changes,
//! a whole added or removed line marked as changed words, word marks missing from a replace or
//! landing inside a UTF-8 character, a segment covering its whole line kept, a run collapsed one
//! line too early or too late at the start, middle or end, collapsed ids shifting between calls,
//! `region_of` missing a hidden line or naming a shown one, split rows unpaired or missing a
//! filler, and the view painting rows other than the model's, ignoring a block's line, or
//! reporting the wrong side and line to the add hook.

// A one-range word list is the common case, not a mistaken `vec![a..b]`.
#![allow(clippy::single_range_in_vec_init)]

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ops::Range;
use std::rc::Rc;

use crate::scale::zpx;
use gpui::{
    div, AppContext as _, Context, IntoElement, Modifiers, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, Window,
};
use serde_json::{json, Value};

use super::{diff, row_json, split_json, DiffView, Kind, Line, Mode, Pair, Row, Side, SplitRow};
use crate::theme::{self, Tokens};
use crate::track::Tracker;

fn line(
    kind: Kind,
    old: Option<u32>,
    new: Option<u32>,
    text: &str,
    words: &[Range<usize>],
) -> Line {
    Line {
        kind,
        old,
        new,
        text: text.into(),
        words: words.to_vec(),
    }
}

fn same(old: u32, new: u32, text: &str) -> Line {
    line(Kind::Context, Some(old), Some(new), text, &[])
}

fn added(new: u32, text: &str, words: &[Range<usize>]) -> Line {
    line(Kind::Added, None, Some(new), text, words)
}

fn removed(old: u32, text: &str, words: &[Range<usize>]) -> Line {
    line(Kind::Removed, Some(old), None, text, words)
}

fn ctx(old: u32, new: u32, text: &str) -> Row {
    Row::Line(same(old, new, text))
}

fn add(new: u32, text: &str, words: &[Range<usize>]) -> Row {
    Row::Line(added(new, text, words))
}

fn del(old: u32, text: &str, words: &[Range<usize>]) -> Row {
    Row::Line(removed(old, text, words))
}

fn fold(id: u32, count: u32) -> Row {
    Row::Collapsed { id, count }
}

fn pair(left: Option<Line>, right: Option<Line>) -> SplitRow {
    SplitRow::Pair(Pair { left, right })
}

/// Lines `l<from>` through `l<to>`, with no final newline.
fn numbered(from: u32, to: u32) -> Vec<String> {
    (from..=to).map(|n| format!("l{n}")).collect()
}

fn text(lines: &[String]) -> String {
    lines.join("\n")
}

/// Context rows for `l<from>..=l<to>` on the original side, offset by `shift` on the modified.
fn ctx_run(from: u32, to: u32, shift: u32) -> Vec<Row> {
    (from..=to)
        .map(|n| ctx(n, n + shift, &format!("l{n}")))
        .collect()
}

fn none() -> BTreeSet<u32> {
    BTreeSet::new()
}

#[test]
fn crlf_splits_and_a_lone_cr_stays_in_its_line_like_str_lines() {
    let d = diff("a\r\nb\rc\n", "a\nb\rc\n");
    assert_eq!(
        d.unified(&none()),
        vec![ctx(1, 1, "a"), ctx(2, 2, "b\rc"), ctx(3, 3, "")]
    );
    assert_eq!(d.text(Side::Original, 2), Some("b\rc"));
    assert_eq!(
        d.text(Side::Original, 2),
        "a\r\nb\rc\n".lines().nth(1),
        "line 2 is the server's line 2"
    );
    let d = diff("x\r\r\ny", "x\r\ny");
    assert_eq!(
        d.unified(&none()),
        vec![del(1, "x\r", &[1..2]), add(1, "x", &[]), ctx(2, 2, "y")]
    );
    assert_eq!(diff("\r", "").line_count(Side::Original), 1);
}

#[test]
fn a_missing_final_newline_is_an_empty_line_removed_or_added() {
    let d = diff("a\nb\n", "a\nb");
    assert_eq!(
        d.unified(&none()),
        vec![ctx(1, 1, "a"), ctx(2, 2, "b"), del(3, "", &[])]
    );
    assert_eq!(d.text(Side::Original, 3), Some(""));
    assert_eq!(d.text(Side::Modified, 3), None);
    assert_eq!(d.line_count(Side::Original), 3);
    assert_eq!(d.line_count(Side::Modified), 2);
    assert_eq!(
        diff("a\nb", "a\nb\n").unified(&none()),
        vec![ctx(1, 1, "a"), ctx(2, 2, "b"), add(3, "", &[])]
    );
}

#[test]
fn an_empty_side_has_no_lines_and_makes_the_diff_one_sided() {
    let d = diff("", "x\ny\n");
    assert_eq!(
        d.unified(&none()),
        vec![add(1, "x", &[]), add(2, "y", &[]), add(3, "", &[])]
    );
    assert!(d.one_sided());
    assert_eq!(d.line_count(Side::Original), 0);
    let d = diff("x", "");
    assert_eq!(d.unified(&none()), vec![del(1, "x", &[])]);
    assert!(d.one_sided());
    assert_eq!(diff("", "").unified(&none()), vec![]);
    assert!(!diff("x", "y").one_sided());
}

#[test]
fn identical_sides_collapse_whole_only_from_six_lines() {
    let five = text(&numbered(1, 5));
    assert_eq!(diff(&five, &five).unified(&none()), ctx_run(1, 5, 0));
    let six = text(&numbered(1, 6));
    let d = diff(&six, &six);
    assert_eq!(d.unified(&none()), vec![fold(0, 6)]);
    assert_eq!(
        d.split(&none()),
        vec![SplitRow::Collapsed { id: 0, count: 6 }]
    );
    assert_eq!(d.unified(&BTreeSet::from([0])), ctx_run(1, 6, 0));
    assert_eq!(d.region_of(Side::Original, 1), Some(0));
    assert_eq!(d.region_of(Side::Modified, 6), Some(0));
    assert!(!d.one_sided());
}

#[test]
fn a_pure_add_or_delete_marks_no_words() {
    assert_eq!(
        diff("a\nb\nc", "a\nb\nNEW\nc").unified(&none()),
        vec![
            ctx(1, 1, "a"),
            ctx(2, 2, "b"),
            add(3, "NEW", &[]),
            ctx(3, 4, "c")
        ]
    );
    assert_eq!(
        diff("a\nGONE\nb", "a\nb").unified(&none()),
        vec![ctx(1, 1, "a"), del(2, "GONE", &[]), ctx(3, 2, "b")]
    );
}

#[test]
fn a_replace_shows_removed_before_added_with_changed_characters_marked() {
    assert_eq!(
        diff("let x = 1;\nend", "let y = 1;\nend").unified(&none()),
        vec![
            del(1, "let x = 1;", &[4..5]),
            add(1, "let y = 1;", &[4..5]),
            ctx(2, 2, "end"),
        ]
    );
}

#[test]
fn a_changed_segment_covering_its_whole_line_is_dropped() {
    assert_eq!(
        diff("a1\nzzz\nend", "a2\nqqq\nend").unified(&none()),
        vec![
            del(1, "a1", &[1..2]),
            del(2, "zzz", &[]),
            add(1, "a2", &[1..2]),
            add(2, "qqq", &[]),
            ctx(3, 3, "end"),
        ]
    );
    // A line the replace adds whole is marked no more than a pure add's.
    assert_eq!(
        diff("k: 1\nend", "k: 2\nnew\nend").unified(&none()),
        vec![
            del(1, "k: 1", &[3..4]),
            add(1, "k: 2", &[3..4]),
            add(2, "new", &[]),
            ctx(2, 3, "end"),
        ]
    );
}

#[test]
fn word_ranges_land_on_char_boundaries() {
    let d = diff("café ☕ 1", "café ☕ 2");
    assert_eq!(
        d.unified(&none()),
        vec![
            del(1, "café ☕ 1", &[10..11]),
            add(1, "café ☕ 2", &[10..11])
        ]
    );
    assert_eq!(
        diff("naïve", "naive").unified(&none()),
        vec![del(1, "naïve", &[2..4]), add(1, "naive", &[2..3])]
    );
    let d = diff("ünï ☕ cödé", "ūnî ☔ cōdè");
    for row in d.unified(&none()) {
        let Row::Line(l) = row else { continue };
        for w in &l.words {
            assert!(
                l.text.is_char_boundary(w.start) && l.text.is_char_boundary(w.end),
                "{w:?} splits a character in {:?}",
                l.text
            );
        }
    }
}

/// `n` lines then `NEW` inserted, then `tail` more: the inserted line is the only change.
fn insert_after(n: u32, tail: u32) -> (String, String) {
    let old = numbered(1, n + tail);
    let mut new = old.clone();
    new.insert(n as usize, "NEW".into());
    (text(&old), text(&new))
}

#[test]
fn a_run_at_the_start_collapses_from_nine_lines_keeping_three_before_the_change() {
    let (old, new) = insert_after(8, 0);
    let mut want = ctx_run(1, 8, 0);
    want.push(add(9, "NEW", &[]));
    assert_eq!(diff(&old, &new).unified(&none()), want);

    let (old, new) = insert_after(9, 0);
    let mut want = vec![fold(0, 6)];
    want.extend(ctx_run(7, 9, 0));
    want.push(add(10, "NEW", &[]));
    assert_eq!(diff(&old, &new).unified(&none()), want);
}

#[test]
fn a_run_at_the_end_collapses_from_nine_lines_keeping_three_after_the_change() {
    let (old, new) = insert_after(0, 8);
    let mut want = vec![add(1, "NEW", &[])];
    want.extend(ctx_run(1, 8, 1));
    assert_eq!(diff(&old, &new).unified(&none()), want);

    let (old, new) = insert_after(0, 9);
    let mut want = vec![add(1, "NEW", &[])];
    want.extend(ctx_run(1, 3, 1));
    want.push(fold(0, 6));
    assert_eq!(diff(&old, &new).unified(&none()), want);
}

/// `NEW1`, then `l1..l<n>` unchanged, then `NEW2`.
fn between(n: u32) -> (String, String) {
    let old = numbered(1, n);
    let mut new = old.clone();
    new.insert(0, "NEW1".into());
    new.push("NEW2".into());
    (text(&old), text(&new))
}

#[test]
fn a_run_between_changes_collapses_from_twelve_lines_keeping_three_each_side() {
    for n in [6, 11] {
        let (old, new) = between(n);
        let mut want = vec![add(1, "NEW1", &[])];
        want.extend(ctx_run(1, n, 1));
        want.push(add(n + 2, "NEW2", &[]));
        assert_eq!(diff(&old, &new).unified(&none()), want, "a {n}-line run");
    }
    let (old, new) = between(12);
    let mut want = vec![add(1, "NEW1", &[])];
    want.extend(ctx_run(1, 3, 1));
    want.push(fold(0, 6));
    want.extend(ctx_run(10, 12, 1));
    want.push(add(14, "NEW2", &[]));
    assert_eq!(diff(&old, &new).unified(&none()), want);
}

#[test]
fn collapsed_ids_count_in_order_stay_stable_and_expand_one_at_a_time() {
    let (old, new) = insert_after(15, 15);
    let d = diff(&old, &new);
    let mut want = vec![fold(0, 12)];
    want.extend(ctx_run(13, 15, 0));
    want.push(add(16, "NEW", &[]));
    want.extend(ctx_run(16, 18, 1));
    want.push(fold(1, 12));
    assert_eq!(d.unified(&none()), want);
    assert_eq!(diff(&old, &new).unified(&none()), want);

    let mut want = vec![fold(0, 12)];
    want.extend(ctx_run(13, 15, 0));
    want.push(add(16, "NEW", &[]));
    want.extend(ctx_run(16, 30, 1));
    assert_eq!(d.unified(&BTreeSet::from([1])), want);
}

#[test]
fn region_of_names_the_collapsed_region_holding_a_line_on_either_side() {
    let (old, new) = insert_after(15, 15);
    let d = diff(&old, &new);
    assert_eq!(d.region_of(Side::Original, 1), Some(0));
    assert_eq!(d.region_of(Side::Original, 12), Some(0));
    assert_eq!(d.region_of(Side::Modified, 12), Some(0));
    assert_eq!(d.region_of(Side::Original, 13), None);
    assert_eq!(d.region_of(Side::Modified, 16), None, "the added line");
    assert_eq!(
        d.region_of(Side::Modified, 19),
        None,
        "old 18, in the margin"
    );
    assert_eq!(d.region_of(Side::Original, 19), Some(1));
    assert_eq!(d.region_of(Side::Modified, 20), Some(1));
    assert_eq!(d.region_of(Side::Original, 30), Some(1));
    assert_eq!(d.region_of(Side::Modified, 31), Some(1));
    assert_eq!(d.region_of(Side::Original, 31), None, "past the end");
    assert_eq!(d.region_of(Side::Original, 0), None);
}

#[test]
fn split_pairs_a_replace_row_by_row_with_fillers_for_the_shorter_side() {
    assert_eq!(
        diff("a\nold\nz", "a\nn1\nn2\nn3\nz").split(&none()),
        vec![
            pair(Some(same(1, 1, "a")), Some(same(1, 1, "a"))),
            pair(Some(removed(2, "old", &[])), Some(added(2, "n1", &[]))),
            pair(None, Some(added(3, "n2", &[]))),
            pair(None, Some(added(4, "n3", &[]))),
            pair(Some(same(3, 5, "z")), Some(same(3, 5, "z"))),
        ]
    );
    assert_eq!(
        diff("o1\no2\no3", "n").split(&none()),
        vec![
            pair(Some(removed(1, "o1", &[])), Some(added(1, "n", &[]))),
            pair(Some(removed(2, "o2", &[])), None),
            pair(Some(removed(3, "o3", &[])), None),
        ]
    );
}

/// Two collapsed regions around one replaced line: 0 is `l1..l9`, 1 is `l17..l25`.
fn fixture() -> (String, String) {
    let mut old = numbered(1, 25);
    let mut new = old.clone();
    old[12] = "x = 1".into();
    new[12] = "x = 2".into();
    (text(&old), text(&new))
}

struct Note;

impl Render for Note {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().h(zpx(40.)).child("a thread")
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        Tracker::clear(cx);
        let _ = window.draw(cx);
    });
}

fn dump(view: &gpui::Entity<DiffView>, cx: &mut VisualTestContext) -> Value {
    view.read_with(cx, |v, _| v.dump())
}

fn click(id: &str, cx: &mut VisualTestContext) {
    let bounds = cx
        .update(|_, cx| Tracker::find(cx, id))
        .unwrap_or_else(|| panic!("{id} is not painted"));
    cx.simulate_click(bounds.center(), Modifiers::default());
    draw(cx);
}

#[gpui::test]
fn the_view_paints_the_model_rows_with_a_block_and_reports_adds(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(theme::Mode::Dark, Tokens::dark(), cx);
    });
    let (old, new) = fixture();
    let model = diff(&old, &new);
    let unified = |expanded: &[u32]| -> Vec<Value> {
        let rows = model.unified(&expanded.iter().copied().collect());
        rows.iter()
            .enumerate()
            .map(|(ix, r)| row_json(ix, r))
            .collect()
    };
    let (view, cx) =
        cx.add_window_view(|_, cx| DiffView::new(&old, &new, Some("a.rs"), Mode::Unified, cx));
    draw(cx);
    assert_eq!(dump(&view, cx)["painted"], json!(unified(&[])));

    let note = cx.new(|_| Note);
    view.update(cx, |v, cx| {
        v.set_blocks(vec![(Side::Original, 4, note.into())], cx)
    });
    draw(cx);
    let d = dump(&view, cx);
    assert_eq!(
        d["painted"],
        json!(unified(&[0])),
        "the block opens region 0"
    );
    assert_eq!(
        d["blocks"],
        json!([{ "row": 3, "side": "original", "line": 4 }])
    );
    let replaced = &d["painted"][12];
    assert_eq!(
        *replaced,
        json!({ "ix": 12, "kind": "removed", "old": 13, "new": null, "text": "x = 1", "words": [[4, 5]] })
    );

    click("diff-expand:1", cx);
    assert_eq!(dump(&view, cx)["painted"], json!(unified(&[0, 1])));

    let added: Rc<RefCell<Vec<(Side, u32)>>> = Rc::default();
    let record = added.clone();
    view.update(cx, |v, cx| {
        v.set_on_add(
            Some(Rc::new(move |side, line, _, _| {
                record.borrow_mut().push((side, line))
            })),
            cx,
        )
    });
    draw(cx);
    // Tauri's unified view offers comments on the modified side only.
    assert_eq!(cx.update(|_, cx| Tracker::find(cx, "diff-add:o:13")), None);
    click("diff-add:m:20", cx);

    view.update(cx, |v, cx| v.set_mode(Mode::Split, cx));
    draw(cx);
    let split: Vec<Value> = model
        .split(&BTreeSet::from([0, 1]))
        .iter()
        .enumerate()
        .map(|(ix, r)| split_json(ix, r))
        .collect();
    let d = dump(&view, cx);
    assert_eq!(d["mode"], "split");
    assert_eq!(d["painted"], json!(split));
    assert_eq!(
        d["blocks"],
        json!([{ "row": 3, "side": "original", "line": 4 }])
    );
    click("diff-add:m:13", cx);
    click("diff-add:o:20", cx);
    assert_eq!(
        *added.borrow(),
        vec![
            (Side::Modified, 20),
            (Side::Modified, 13),
            (Side::Original, 20),
        ]
    );
}
