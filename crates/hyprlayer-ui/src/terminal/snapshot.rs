use ghostty_vt::{CellColor, CellRead, CellWide, RgbColor, RowAt, Terminal};
use gpui::{Hsla, Rgba};

use super::boxdraw;

/// What the grid paints with: the desktop's terminal theme plus its selection tint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    pub foreground: Hsla,
    pub background: Hsla,
    pub cursor: Hsla,
    pub ansi: [Hsla; 16],
    pub selection: Hsla,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub col: u16,
    pub cells: u16,
    pub text: String,
    pub fg: Hsla,
    pub bg: Option<Hsla>,
    pub bold: bool,
    pub italic: bool,
    pub underline: Option<u8>,
    pub strike: bool,
    /// Each glyph spans two cells.
    pub wide: bool,
    /// A box-drawing or block glyph, painted as geometry so neighbours join.
    pub boxed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cursor {
    pub col: u16,
    pub row: u16,
    pub shape: CursorShape,
    /// The cell under a block cursor, painted in the background colour.
    pub text: String,
    pub wide: bool,
}

/// A cell on the whole screen: history rows first, oldest at 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub row: usize,
    pub col: u16,
}

/// Inclusive on both ends, `start <= end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: Point,
    pub end: Point,
}

/// Inclusive viewport columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Highlight {
    pub row: u16,
    pub start: u16,
    pub end: u16,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub cols: u16,
    pub rows: u16,
    pub lines: Vec<Vec<Run>>,
    pub cursor: Option<Cursor>,
    pub selection: Vec<Highlight>,
    pub link: Option<Highlight>,
    /// IME composition, drawn at the cursor.
    pub preedit: Option<String>,
    pub focused: bool,
}

fn hsla(c: RgbColor) -> Hsla {
    Rgba {
        r: f32::from(c.r) / 255.0,
        g: f32::from(c.g) / 255.0,
        b: f32::from(c.b) / 255.0,
        a: 1.0,
    }
    .into()
}

impl Colors {
    fn of(&self, c: CellColor, palette: &[RgbColor; 256]) -> Hsla {
        match c {
            CellColor::Palette(i) if i < 16 => self.ansi[usize::from(i)],
            CellColor::Palette(i) => hsla(palette[usize::from(i)]),
            CellColor::Rgb(rgb) => hsla(rgb),
        }
    }
}

/// The screen row the viewport's top shows.
pub fn viewport_top(t: &Terminal) -> usize {
    t.scrollbar().map(|s| s.offset).unwrap_or(0)
}

impl Snapshot {
    /// The viewport as the grid paints it.
    pub fn read(t: &Terminal, colors: &Colors, selection: Option<Span>, focused: bool) -> Self {
        let (cols, rows) = (t.cols().unwrap_or(0), t.rows().unwrap_or(0));
        let palette = ghostty_vt::default_palette();
        let lines = (0..rows)
            .map(|y| row_runs(t, y, colors, &palette))
            .collect();
        let top = viewport_top(t);
        let cursor = cursor(t, top, rows);
        Self {
            cols,
            rows,
            lines,
            cursor,
            selection: selection
                .map(|span| highlights(span, top, rows, cols))
                .unwrap_or_default(),
            link: None,
            preedit: None,
            focused,
        }
    }

    /// Each row's text by column, as `FrameScreen` reads cells: what the grid was asked to draw.
    pub fn text(&self) -> Vec<String> {
        self.lines.iter().map(|runs| line_text(runs)).collect()
    }
}

/// Runs laid at their columns, blank cells as spaces, trailing blanks trimmed.
pub fn line_text(runs: &[Run]) -> String {
    let mut out = String::new();
    let mut at = 0u16;
    for run in runs {
        while at < run.col {
            out.push(' ');
            at += 1;
        }
        out.push_str(&run.text);
        at += run.cells;
    }
    out.truncate(out.trim_end().len());
    out
}

fn row_runs(t: &Terminal, y: u16, colors: &Colors, palette: &[RgbColor; 256]) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut col = 0u16;
    let _ = t.for_each_row_cell(RowAt::Viewport(y.into()), |cell: CellRead<'_>| {
        // Counted with the wide cell before it.
        if cell.wide == CellWide::SpacerTail {
            return;
        }
        let s = cell.style;
        let mut fg = s
            .fg_color
            .map_or(colors.foreground, |c| colors.of(c, palette));
        let mut bg = s.bg_color.map(|c| colors.of(c, palette));
        if s.inverse {
            let under = bg.unwrap_or(colors.background);
            bg = Some(fg);
            fg = under;
        }
        if s.faint {
            fg.a *= 0.5;
        }
        let blank = cell.graphemes.is_empty() || s.invisible;
        let text: String = if blank {
            " ".into()
        } else {
            cell.graphemes
                .iter()
                .filter_map(|&c| char::from_u32(c))
                .collect()
        };
        let wide = cell.wide == CellWide::Wide;
        let cells = if wide { 2 } else { 1 };
        let boxed = !blank && boxdraw::draws(&text);
        let run = Run {
            col,
            cells,
            text,
            fg,
            bg,
            bold: s.bold,
            italic: s.italic,
            underline: (s.underlined || cell.hyperlink.is_some()).then_some(s.underline.max(1)),
            strike: s.strikethrough,
            wide,
            boxed,
        };
        col += cells;
        match runs.last_mut() {
            Some(last) if !wide && !boxed && joins(last, &run) => {
                last.text.push_str(&run.text);
                last.cells += 1;
            }
            _ => runs.push(run),
        }
    });
    // A trailing run of plain blanks paints nothing.
    while runs
        .last()
        .is_some_and(|r| r.bg.is_none() && r.underline.is_none() && r.text.trim().is_empty())
    {
        runs.pop();
    }
    runs
}

fn joins(last: &Run, next: &Run) -> bool {
    !last.wide
        && !last.boxed
        && last.fg == next.fg
        && last.bg == next.bg
        && last.bold == next.bold
        && last.italic == next.italic
        && last.underline == next.underline
        && last.strike == next.strike
}

fn cursor(t: &Terminal, top: usize, rows: u16) -> Option<Cursor> {
    if !t.cursor_visible().unwrap_or(false) {
        return None;
    }
    let (x, y) = (t.cursor_x().ok()?, t.cursor_y().ok()?);
    // The cursor is on the active screen; scrolled back, it may be off the viewport.
    let active_top = t.total_rows().ok()?.saturating_sub(usize::from(rows));
    let row = (active_top + usize::from(y)).checked_sub(top)?;
    if row >= usize::from(rows) {
        return None;
    }
    let shape = match t.cursor_shape().unwrap_or(0) {
        3 | 4 => CursorShape::Underline,
        5 | 6 => CursorShape::Bar,
        _ => CursorShape::Block,
    };
    let (mut text, mut wide) = (String::new(), false);
    let mut at = 0u16;
    let _ = t.for_each_row_cell(RowAt::Viewport(row as u32), |cell| {
        if at == x {
            text = cell
                .graphemes
                .iter()
                .filter_map(|&c| char::from_u32(c))
                .collect();
            wide = cell.wide == CellWide::Wide;
        }
        at += 1;
    });
    Some(Cursor {
        col: x,
        row: row as u16,
        shape,
        text,
        wide,
    })
}

fn highlights(span: Span, top: usize, rows: u16, cols: u16) -> Vec<Highlight> {
    let last = cols.saturating_sub(1);
    (span.start.row..=span.end.row)
        .filter_map(|row| {
            let y = row.checked_sub(top)?;
            (y < usize::from(rows)).then(|| Highlight {
                row: y as u16,
                start: if row == span.start.row {
                    span.start.col
                } else {
                    0
                },
                end: if row == span.end.row {
                    span.end.col.min(last)
                } else {
                    last
                },
            })
        })
        .collect()
}
