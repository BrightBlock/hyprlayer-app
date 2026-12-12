use std::rc::Rc;
use std::sync::OnceLock;

use ghostty_vt::{
    CellColor, CellWide, CursorVisualStyle, Dirty, RenderCursor, RenderState, RgbColor,
    RowCellIter, RowCells, RowIterator, Terminal,
};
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

/// One viewport row's runs plus a revision bumped only when the row is re-read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub rev: u64,
    pub runs: Vec<Run>,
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
    pub lines: Vec<Rc<Row>>,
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

fn default_hsla_palette() -> &'static [Hsla; 256] {
    static PALETTE: OnceLock<[Hsla; 256]> = OnceLock::new();
    PALETTE.get_or_init(|| ghostty_vt::default_palette().map(hsla))
}

fn palette_for(colors: &Colors) -> [Hsla; 256] {
    let mut palette = *default_hsla_palette();
    palette[..16].copy_from_slice(&colors.ansi);
    palette
}

fn color_of(c: CellColor, palette: &[Hsla; 256]) -> Hsla {
    match c {
        CellColor::Palette(i) => palette[usize::from(i)],
        CellColor::Rgb(rgb) => hsla(rgb),
    }
}

fn cursor_shape(style: CursorVisualStyle) -> CursorShape {
    match style {
        CursorVisualStyle::Underline => CursorShape::Underline,
        CursorVisualStyle::Bar => CursorShape::Bar,
        CursorVisualStyle::Block | CursorVisualStyle::BlockHollow => CursorShape::Block,
    }
}

/// The screen row the viewport's top shows.
pub fn viewport_top(t: &Terminal) -> usize {
    t.scrollbar().map(|s| s.offset).unwrap_or(0)
}

/// Incremental viewport reader backed by `ghostty_vt::RenderState` dirty-row tracking.
/// Unchanged frames skip reading the grid altogether and reuse cached `Rc<Row>`s.
pub struct SnapshotCache {
    state: RenderState,
    row_iter: RowIterator,
    row_cells: RowCells,
    utf8_buf: Vec<u8>,
    cell_text: String,
    colors: Option<Colors>,
    palette: [Hsla; 256],
    cols: u16,
    rows: u16,
    lines: Vec<Rc<Row>>,
    next_rev: u64,
    last_cursor: Option<RenderCursor>,
    cursor: Option<Cursor>,
    rows_read: u64,
}

impl Default for SnapshotCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotCache {
    pub fn new() -> Self {
        Self {
            state: RenderState::new().expect("a ghostty render state"),
            row_iter: RowIterator::new().expect("a ghostty row iterator"),
            row_cells: RowCells::new().expect("ghostty row cells"),
            utf8_buf: Vec::with_capacity(64),
            cell_text: String::with_capacity(64),
            colors: None,
            palette: *default_hsla_palette(),
            cols: 0,
            rows: 0,
            lines: Vec::new(),
            next_rev: 1,
            last_cursor: None,
            cursor: None,
            rows_read: 0,
        }
    }

    /// Total number of viewport rows read from `ghostty-vt` across all `read` calls.
    pub fn rows_read(&self) -> u64 {
        self.rows_read
    }

    pub fn read(
        &mut self,
        t: &Terminal,
        colors: &Colors,
        selection: Option<Span>,
        link: Option<Highlight>,
        preedit: Option<String>,
        focused: bool,
    ) -> Snapshot {
        let _ = self.state.update(t);
        let dirty = self.state.dirty().unwrap_or(Dirty::Full);
        let cols = self.state.cols().unwrap_or(0);
        let rows = self.state.rows().unwrap_or(0);
        let rc = self.state.cursor().ok();

        let colors_changed = self.colors.as_ref() != Some(colors);
        if colors_changed {
            self.colors = Some(*colors);
            self.palette = palette_for(colors);
        }
        let size_changed = (cols, rows) != (self.cols, self.rows);
        if size_changed {
            (self.cols, self.rows) = (cols, rows);
            self.lines.resize_with(usize::from(rows), Rc::default);
        }

        let cursor_vp = rc.filter(|c| c.visible).and_then(|c| c.viewport);
        let mut cursor_cell = None;
        let mut cursor_row_updated = false;
        let full = colors_changed || size_changed || dirty == Dirty::Full;

        if full || dirty == Dirty::Partial {
            let mut all_ok = false;
            if let Ok(mut iter) = self.state.populate_row_iterator(&mut self.row_iter) {
                all_ok = true;
                let mut y = 0u16;
                loop {
                    let row_y = if full {
                        if !iter.next() {
                            break;
                        }
                        let current = y;
                        y += 1;
                        current
                    } else {
                        let Some(dirty_y) = iter.next_dirty() else {
                            break;
                        };
                        dirty_y
                    };
                    if let Ok(mut cells) = iter.populate_cells(&mut self.row_cells) {
                        let want_cursor = cursor_vp.filter(|vp| vp.y == row_y).map(|vp| vp.x);
                        let (runs, captured) = read_row(
                            &mut cells,
                            colors,
                            &self.palette,
                            want_cursor,
                            &mut self.utf8_buf,
                            &mut self.cell_text,
                        );
                        if let Some(cell) = captured {
                            cursor_cell = Some(cell);
                        }
                        if want_cursor.is_some() {
                            cursor_row_updated = true;
                        }
                        if let Some(slot) = self.lines.get_mut(usize::from(row_y)) {
                            if slot.runs != runs {
                                let rev = self.next_rev;
                                self.next_rev += 1;
                                *slot = Rc::new(Row { rev, runs });
                            }
                        }
                        self.rows_read += 1;
                    } else {
                        all_ok = false;
                    }
                }
            }
            if all_ok {
                let _ = self.state.clean();
            }
        }

        if self.last_cursor != rc || cursor_row_updated || full {
            self.last_cursor = rc;
            self.cursor = rc.filter(|c| c.visible).and_then(|c| {
                let vp = c.viewport?;
                let (text, wide) = cursor_cell.unwrap_or_else(|| {
                    read_single_cell(
                        &self.state,
                        &mut self.row_iter,
                        &mut self.row_cells,
                        vp.y,
                        vp.x,
                        &mut self.utf8_buf,
                        &mut self.cell_text,
                    )
                });
                Some(Cursor {
                    col: vp.x,
                    row: vp.y,
                    shape: cursor_shape(c.visual_style),
                    text,
                    wide,
                })
            });
        }

        let selection = selection
            .map(|span| highlights(span, viewport_top(t), rows, cols))
            .unwrap_or_default();
        Snapshot {
            cols,
            rows,
            lines: self.lines.clone(),
            cursor: self.cursor.clone(),
            selection,
            link,
            preedit,
            focused,
        }
    }
}

/// Runs laid at their columns, blank cells as spaces, trailing blanks trimmed.
#[cfg(any(debug_assertions, feature = "drive-bridge"))]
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

fn read_row(
    cells: &mut RowCellIter<'_>,
    colors: &Colors,
    palette: &[Hsla; 256],
    want_cursor_x: Option<u16>,
    utf8_buf: &mut Vec<u8>,
    cell_text: &mut String,
) -> (Vec<Run>, Option<(String, bool)>) {
    let mut runs: Vec<Run> = Vec::new();
    let mut cursor_cell = None;
    let mut x = 0u16;
    while cells.next() {
        let col = x;
        x += 1;
        if cells.is_default_blank().unwrap_or(false) {
            if want_cursor_x == Some(col) {
                cursor_cell = Some((String::new(), false));
            }
            continue;
        }
        let Ok(basic) = cells.basic_data() else {
            continue;
        };
        // Counted with the wide cell before it.
        if basic.wide == CellWide::SpacerTail {
            if want_cursor_x == Some(col) {
                cursor_cell = Some((String::new(), false));
            }
            continue;
        }
        let mut style = basic.style;
        // Cells cleared with a background color carry it in content_tag with style_id == 0.
        if !basic.has_styling {
            if let Ok(Some(bg)) = cells.content_bg_color() {
                style.bg_color = Some(bg);
            }
        }
        let mut fg = style
            .fg_color
            .map_or(colors.foreground, |c| color_of(c, palette));
        let mut bg = style.bg_color.map(|c| color_of(c, palette));
        if style.inverse {
            let under = bg.unwrap_or(colors.background);
            bg = Some(fg);
            fg = under;
        }
        if style.faint {
            fg.a *= 0.5;
        }
        cell_text.clear();
        let _ = cells.grapheme_text_into(utf8_buf, cell_text);
        let wide = basic.wide == CellWide::Wide;
        if want_cursor_x == Some(col) {
            cursor_cell = Some((cell_text.clone(), wide));
        }
        let blank = cell_text.is_empty() || style.invisible;
        let boxed = !blank && boxdraw::draws(cell_text);
        let underline = (style.underlined || basic.has_hyperlink).then_some(style.underline.max(1));
        let strike = style.strikethrough;
        if blank && bg.is_none() && underline.is_none() && !strike {
            continue;
        }
        let cells_wide = if wide { 2 } else { 1 };
        let joined = !wide
            && !boxed
            && matches!(
                runs.last(),
                Some(last)
                    if last.col + last.cells == col
                        && !last.wide
                        && !last.boxed
                        && last.fg == fg
                        && last.bg == bg
                        && last.bold == style.bold
                        && last.italic == style.italic
                        && last.underline == underline
                        && last.strike == strike
            );
        if joined {
            if let Some(last) = runs.last_mut() {
                if blank {
                    last.text.push(' ');
                } else {
                    last.text.push_str(cell_text);
                }
                last.cells += 1;
            }
        } else {
            let text = if blank {
                String::from(" ")
            } else {
                cell_text.clone()
            };
            runs.push(Run {
                col,
                cells: cells_wide,
                text,
                fg,
                bg,
                bold: style.bold,
                italic: style.italic,
                underline,
                strike,
                wide,
                boxed,
            });
        }
    }
    // A trailing run of plain blanks paints nothing.
    while runs
        .last()
        .is_some_and(|r| r.bg.is_none() && r.underline.is_none() && r.text.trim().is_empty())
    {
        runs.pop();
    }
    (runs, cursor_cell)
}

fn read_single_cell(
    state: &RenderState,
    row_iter: &mut RowIterator,
    row_cells: &mut RowCells,
    row: u16,
    col: u16,
    utf8_buf: &mut Vec<u8>,
    cell_text: &mut String,
) -> (String, bool) {
    let Ok(mut rows) = state.populate_row_iterator(row_iter) else {
        return (String::new(), false);
    };
    for _ in 0..=row {
        if !rows.next() {
            return (String::new(), false);
        }
    }
    let Ok(mut cells) = rows.populate_cells(row_cells) else {
        return (String::new(), false);
    };
    if cells.select(col).is_err() || cells.is_default_blank().unwrap_or(false) {
        return (String::new(), false);
    }
    let wide = cells.wide().is_ok_and(|w| w == CellWide::Wide);
    cell_text.clear();
    let _ = cells.grapheme_text_into(utf8_buf, cell_text);
    (cell_text.clone(), wide)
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
