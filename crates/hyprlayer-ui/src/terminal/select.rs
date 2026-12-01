use ghostty_vt::{CellWide, RowAt, Terminal};

use super::snapshot::{viewport_top, Point, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Cell,
    Word,
    Line,
}

/// A drag from `anchor` to `head`, grown to whole words or lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Point,
    pub head: Point,
    pub unit: Unit,
}

impl Selection {
    pub fn span(&self, t: &Terminal) -> Span {
        let (start, end) = if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        };
        let last = t.cols().unwrap_or(1).saturating_sub(1);
        match self.unit {
            Unit::Cell => Span { start, end },
            Unit::Line => Span {
                start: Point {
                    row: start.row,
                    col: 0,
                },
                end: Point {
                    row: end.row,
                    col: last,
                },
            },
            Unit::Word => Span {
                start: word(t, start).map_or(start, |(s, _)| s),
                end: word(t, end).map_or(end, |(_, e)| e),
            },
        }
    }

    pub fn text(&self, t: &Terminal) -> String {
        let span = self.span(t);
        t.read_text_screen(
            (span.start.col, span.start.row as u32),
            (span.end.col, span.end.row as u32),
            false,
        )
        .unwrap_or_default()
    }
}

/// The word around `at`, which must be on the viewport; whitespace is no word.
fn word(t: &Terminal, at: Point) -> Option<(Point, Point)> {
    let y = at.row.checked_sub(viewport_top(t))? as u32;
    let mut cells = Vec::new();
    t.for_each_row_cell(RowAt::Viewport(y), |cell| {
        let blank = cell.wide != CellWide::SpacerTail
            && cell
                .graphemes
                .first()
                .and_then(|&c| char::from_u32(c))
                .is_none_or(|c| c.is_whitespace() || "\"'`()[]{}<>|".contains(c));
        cells.push(blank);
    })
    .ok()?;
    let x = usize::from(at.col);
    if cells.get(x).is_none_or(|&blank| blank) {
        return None;
    }
    let start = (0..x).rev().take_while(|&i| !cells[i]).last().unwrap_or(x);
    let end = (x + 1..cells.len())
        .take_while(|&i| !cells[i])
        .last()
        .unwrap_or(x);
    Some((
        Point {
            row: at.row,
            col: start as u16,
        },
        Point {
            row: at.row,
            col: end as u16,
        },
    ))
}
