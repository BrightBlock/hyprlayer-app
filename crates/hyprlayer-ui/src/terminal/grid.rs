use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use gpui::{
    canvas, fill, font, outline, point, px, size, App, Bounds, Font, FontStyle, FontWeight, Hsla,
    IntoElement, Pixels, ShapedLine, SharedString, Size, StrikethroughStyle, Styled as _,
    TextAlign, TextRun, UnderlineStyle, Window,
};

use super::boxdraw;
#[cfg(any(debug_assertions, feature = "drive-bridge", test))]
use super::snapshot::line_text;
use super::snapshot::{Colors, CursorShape, Row, Run, Snapshot};
use crate::fonts;

/// Installed monospace families in preference order, should the embedded ones not register.
const FALLBACK_FAMILIES: [&str; 10] = [
    "JetBrainsMono Nerd Font",
    "JetBrainsMono Nerd Font Mono",
    "SF Mono",
    "Menlo",
    "Cascadia Mono",
    "Consolas",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Noto Sans Mono",
    "Ubuntu Mono",
];

#[derive(Clone, Debug)]
pub struct Metrics {
    pub font: Font,
    pub font_size: Pixels,
    pub cell: Size<Pixels>,
}

impl Metrics {
    pub fn new(font_size: Pixels, window: &Window) -> Self {
        // `None` once the embedded faces are known to be registered: the Code font is used.
        static FALLBACK: OnceLock<Option<String>> = OnceLock::new();
        let fallback = FALLBACK.get_or_init(|| {
            let names = window.text_system().all_font_names();
            (!names.iter().any(|n| n == fonts::MONO)).then(|| {
                FALLBACK_FAMILIES
                    .iter()
                    .find(|f| names.iter().any(|n| n == *f))
                    .map_or_else(|| "monospace".to_string(), |f| f.to_string())
            })
        });
        let font = font(
            fallback
                .clone()
                .unwrap_or_else(|| fonts::mono().family.to_string()),
        );
        let id = window.text_system().resolve_font(&font);
        let width = window
            .text_system()
            .advance(id, font_size, 'm')
            .map(|s| s.width)
            .unwrap_or(font_size * 0.6);
        let cell = size(width.max(px(1.0)), (font_size * 1.2).round());
        Self {
            font,
            font_size,
            cell,
        }
    }

    /// The grid that fits `area`, at least one cell each way.
    pub fn fit(&self, area: Size<Pixels>) -> (u16, u16) {
        let count = |len: Pixels, cell: Pixels| (len / cell).floor().clamp(1.0, 1000.0) as u16;
        (
            count(area.width, self.cell.width),
            count(area.height, self.cell.height),
        )
    }

    /// Where the grid that fits `area` sits: centred, so what no whole cell fills splits evenly.
    pub fn place(&self, area: Bounds<Pixels>) -> Bounds<Pixels> {
        let (cols, rows) = self.fit(area.size);
        let grid = size(
            self.cell.width * f32::from(cols),
            self.cell.height * f32::from(rows),
        );
        let half = |room: Pixels, used: Pixels| px((f32::from(room - used) / 2.0).round().max(0.0));
        Bounds::new(
            point(
                area.origin.x + half(area.size.width, grid.width),
                area.origin.y + half(area.size.height, grid.height),
            ),
            grid,
        )
    }
}

/// Per-row `ShapedLine` cache, invalidated per row by `Row::rev` and globally on metrics change.
#[derive(Clone, Default)]
pub struct ShapeCache(Rc<RefCell<ShapeCacheInner>>);

#[derive(Default)]
struct ShapeCacheInner {
    font: Option<Font>,
    font_size: Pixels,
    cell_width: Pixels,
    rows: Vec<Option<ShapedRow>>,
    cursor: Option<CachedCursorGlyph>,
    shape_calls: u64,
}

struct ShapedRow {
    rev: u64,
    line: Option<(u16, ShapedLine)>,
    wide: Vec<(u16, ShapedLine)>,
}

struct CachedCursorGlyph {
    text: String,
    wide: bool,
    color: Hsla,
    line: ShapedLine,
}

impl ShapeCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Total `shape_line` calls issued through this cache.
    pub fn shape_calls(&self) -> u64 {
        self.0.borrow().shape_calls
    }
}

/// Each painted row's text, laid by column: what the E2E tier and the drive bridge read back.
pub type PaintLog = Rc<RefCell<Vec<String>>>;

/// The viewport as text runs and background quads. `on_paint` runs after the grid painted,
/// with its bounds: the view registers its input handler there.
pub fn grid(
    snapshot: Rc<Snapshot>,
    colors: Colors,
    metrics: Metrics,
    cache: ShapeCache,
    log: PaintLog,
    on_paint: impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                paint(
                    &snapshot, &colors, &metrics, &cache, bounds, &log, window, cx,
                );
            });
            on_paint(bounds, window, cx);
        },
    )
    .size_full()
}

fn cell_bounds(
    m: &Metrics,
    origin: gpui::Point<Pixels>,
    col: u16,
    row: u16,
    cells: u16,
) -> Bounds<Pixels> {
    Bounds::new(
        point(
            origin.x + m.cell.width * f32::from(col),
            origin.y + m.cell.height * f32::from(row),
        ),
        size(m.cell.width * f32::from(cells), m.cell.height),
    )
}

fn text_font(m: &Metrics, run: &Run) -> Font {
    let mut f = m.font.clone();
    if run.bold {
        f.weight = FontWeight::BOLD;
    }
    if run.italic {
        f.style = FontStyle::Italic;
    }
    f
}

fn is_visible(run: &Run) -> bool {
    !run.text.trim().is_empty() || run.underline.is_some()
}

fn underline_style(run: &Run) -> Option<UnderlineStyle> {
    run.underline.map(|style| UnderlineStyle {
        thickness: px(1.0),
        color: Some(run.fg),
        wavy: style == 3,
    })
}

fn strike_style(run: &Run) -> Option<StrikethroughStyle> {
    run.strike.then_some(StrikethroughStyle {
        thickness: px(1.0),
        color: Some(run.fg),
    })
}

// Shapes all visible non-boxed, non-wide runs on a row in a single `shape_line` call so colored
// output stays at one shape call per row (intentionally trading away ligature splitting across
// color boundaries when the font is unchanged).
fn shape_row(
    row: &Row,
    colors: &Colors,
    m: &Metrics,
    window: &mut Window,
    shape_calls: &mut u64,
) -> ShapedRow {
    let mut text = String::new();
    let mut text_runs: Vec<TextRun> = Vec::new();
    let mut start_col: Option<u16> = None;
    let mut cursor_col = 0u16;
    let mut wide = Vec::new();

    for run in &row.runs {
        if run.boxed || !is_visible(run) {
            continue;
        }
        if run.wide {
            let shaped_text: SharedString = run.text.clone().into();
            let tr = TextRun {
                len: shaped_text.len(),
                font: text_font(m, run),
                color: run.fg,
                background_color: None,
                underline: underline_style(run),
                strikethrough: strike_style(run),
            };
            let shaped = window.text_system().shape_line(
                shaped_text,
                m.font_size,
                &[tr],
                Some(m.cell.width * 2.0),
            );
            *shape_calls += 1;
            wide.push((run.col, shaped));
            continue;
        }
        if start_col.is_none() {
            start_col = Some(run.col);
            cursor_col = run.col;
        }
        if run.col > cursor_col {
            let gap = usize::from(run.col - cursor_col);
            text.extend(std::iter::repeat_n(' ', gap));
            text_runs.push(TextRun {
                len: gap,
                font: m.font.clone(),
                color: colors.foreground,
                background_color: None,
                underline: None,
                strikethrough: None,
            });
            cursor_col = run.col;
        }
        text.push_str(&run.text);
        text_runs.push(TextRun {
            len: run.text.len(),
            font: text_font(m, run),
            color: run.fg,
            background_color: None,
            underline: underline_style(run),
            strikethrough: strike_style(run),
        });
        cursor_col += run.cells;
    }

    let line = start_col.map(|col| {
        *shape_calls += 1;
        let shaped = window.text_system().shape_line(
            text.into(),
            m.font_size,
            &text_runs,
            Some(m.cell.width),
        );
        (col, shaped)
    });

    ShapedRow {
        rev: row.rev,
        line,
        wide,
    }
}

#[allow(clippy::too_many_arguments)]
fn paint(
    s: &Snapshot,
    colors: &Colors,
    m: &Metrics,
    cache: &ShapeCache,
    bounds: Bounds<Pixels>,
    log: &PaintLog,
    window: &mut Window,
    cx: &mut App,
) {
    let origin = m.place(bounds).origin;
    window.paint_quad(fill(bounds, colors.background));
    for (y, row) in s.lines.iter().enumerate() {
        for run in &row.runs {
            if let Some(bg) = run.bg {
                window.paint_quad(fill(
                    cell_bounds(m, origin, run.col, y as u16, run.cells),
                    bg,
                ));
            }
        }
    }
    for h in &s.selection {
        let cells = h.end.saturating_sub(h.start) + 1;
        window.paint_quad(fill(
            cell_bounds(m, origin, h.start, h.row, cells),
            colors.selection,
        ));
    }

    let mut cache = cache.0.borrow_mut();
    if cache.font.as_ref() != Some(&m.font)
        || cache.font_size != m.font_size
        || cache.cell_width != m.cell.width
    {
        cache.font = Some(m.font.clone());
        cache.font_size = m.font_size;
        cache.cell_width = m.cell.width;
        cache.rows.clear();
        cache.cursor = None;
    }
    cache.rows.resize_with(s.lines.len(), || None);

    for (y, row) in s.lines.iter().enumerate() {
        let y_u16 = y as u16;
        for run in &row.runs {
            if run.boxed {
                let cell = cell_bounds(m, origin, run.col, y_u16, run.cells);
                boxdraw::paint(&run.text, cell, run.fg, window);
            }
        }
        let stale = cache.rows[y]
            .as_ref()
            .is_none_or(|cached| cached.rev != row.rev);
        if stale {
            let shaped = shape_row(row, colors, m, window, &mut cache.shape_calls);
            cache.rows[y] = Some(shaped);
        }
        if let Some(shaped) = &cache.rows[y] {
            let row_y = origin.y + m.cell.height * f32::from(y_u16);
            if let Some((col, line)) = &shaped.line {
                let at = point(origin.x + m.cell.width * f32::from(*col), row_y);
                let _ = line.paint(at, m.cell.height, TextAlign::Left, None, window, cx);
            }
            for (col, line) in &shaped.wide {
                let at = point(origin.x + m.cell.width * f32::from(*col), row_y);
                let _ = line.paint(at, m.cell.height, TextAlign::Left, None, window, cx);
            }
        }
    }

    if let Some(link) = s.link {
        let cells = link.end.saturating_sub(link.start) + 1;
        let cell = cell_bounds(m, origin, link.start, link.row, cells);
        let line = Bounds::new(
            point(cell.origin.x, cell.origin.y + cell.size.height - px(1.0)),
            size(cell.size.width, px(1.0)),
        );
        window.paint_quad(fill(line, colors.foreground));
    }
    if let Some(c) = &s.cursor {
        let cell = cell_bounds(m, origin, c.col, c.row, if c.wide { 2 } else { 1 });
        let bar = px(2.0);
        match (c.shape, s.focused) {
            (CursorShape::Block, true) => {
                window.paint_quad(fill(cell, colors.cursor));
                if !c.text.is_empty() {
                    let hit = cache.cursor.as_ref().is_some_and(|cached| {
                        cached.text == c.text
                            && cached.wide == c.wide
                            && cached.color == colors.background
                    });
                    if !hit {
                        let text: SharedString = c.text.clone().into();
                        let run = TextRun {
                            len: text.len(),
                            font: m.font.clone(),
                            color: colors.background,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let line = window.text_system().shape_line(
                            text,
                            m.font_size,
                            &[run],
                            Some(cell.size.width),
                        );
                        cache.shape_calls += 1;
                        cache.cursor = Some(CachedCursorGlyph {
                            text: c.text.clone(),
                            wide: c.wide,
                            color: colors.background,
                            line,
                        });
                    }
                    if let Some(cached) = &cache.cursor {
                        let _ = cached.line.paint(
                            cell.origin,
                            m.cell.height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                }
            }
            (CursorShape::Block, false) => {
                window.paint_quad(outline(cell, colors.cursor, gpui::BorderStyle::Solid));
            }
            (CursorShape::Underline, _) => window.paint_quad(fill(
                Bounds::new(
                    point(cell.origin.x, cell.origin.y + cell.size.height - bar),
                    size(cell.size.width, bar),
                ),
                colors.cursor,
            )),
            (CursorShape::Bar, _) => window.paint_quad(fill(
                Bounds::new(cell.origin, size(bar, cell.size.height)),
                colors.cursor,
            )),
        }
        if let Some(preedit) = s.preedit.as_deref().filter(|p| !p.is_empty()) {
            let run = TextRun {
                len: preedit.len(),
                font: m.font.clone(),
                color: colors.foreground,
                background_color: None,
                underline: Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(colors.foreground),
                    wavy: false,
                }),
                strikethrough: None,
            };
            let line = window.text_system().shape_line(
                preedit.to_string().into(),
                m.font_size,
                &[run],
                None,
            );
            cache.shape_calls += 1;
            window.paint_quad(fill(
                Bounds::new(
                    cell.origin,
                    size(line.width.max(cell.size.width), cell.size.height),
                ),
                colors.background,
            ));
            let _ = line.paint(
                cell.origin,
                m.cell.height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    }
    #[cfg(any(debug_assertions, feature = "drive-bridge", test))]
    {
        *log.borrow_mut() = s.lines.iter().map(|row| line_text(&row.runs)).collect();
    }
    #[cfg(not(any(debug_assertions, feature = "drive-bridge", test)))]
    let _ = log;
}

#[cfg(test)]
mod tests {
    use ghostty_vt::Terminal;
    use gpui::{Hsla, TestAppContext, VisualTestContext};

    use super::*;
    use crate::terminal::{Point, SnapshotCache, Span};

    fn test_colors() -> Colors {
        Colors {
            foreground: Hsla::white(),
            background: Hsla::black(),
            cursor: Hsla::white(),
            ansi: [Hsla::white(); 16],
            selection: Hsla {
                h: 0.6,
                s: 0.6,
                l: 0.5,
                a: 0.3,
            },
        }
    }

    fn draw_snapshot(
        cx: &mut VisualTestContext,
        snapshot: Rc<Snapshot>,
        colors: Colors,
        cache: &ShapeCache,
        log: &PaintLog,
    ) {
        let cache = cache.clone();
        let log = log.clone();
        cx.draw(
            point(px(0.0), px(0.0)),
            size(px(1200.0), px(800.0)),
            move |window, _| {
                let metrics = Metrics::new(px(13.0), window);
                grid(
                    snapshot.clone(),
                    colors,
                    metrics,
                    cache.clone(),
                    log.clone(),
                    |_, _, _| {},
                )
                .into_any_element()
            },
        );
    }

    #[gpui::test]
    fn colored_output_shapes_once_per_row_and_caches_unchanged_frames(cx: &mut TestAppContext) {
        let mut term = Terminal::new(120, 40, 100).unwrap();
        // 40 rows x 20 distinct ANSI color segments = 800 Runs (what the old per-run loop shaped).
        for row in 0..40u8 {
            if row > 0 {
                term.write(b"\r\n");
            }
            for seg in 0..20u8 {
                let color = 16 + ((row as u16 * 20 + seg as u16) % 216);
                let chunk = format!("\x1b[38;5;{color}ms{seg:02} ");
                term.write(chunk.as_bytes());
            }
        }
        // Hide cursor so shape count reflects only the grid rows.
        term.write(b"\x1b[?25l");

        let colors = test_colors();
        let mut snaps = SnapshotCache::new();
        let initial = Rc::new(snaps.read(&term, &colors, None, None, None, true));
        let total_runs: usize = initial.lines.iter().map(|r| r.runs.len()).sum();
        assert_eq!(
            total_runs, 800,
            "fixture must produce 800 distinct styled runs"
        );

        let cache = ShapeCache::new();
        let log = PaintLog::default();
        let cx_win = cx.add_empty_window();

        // Frame 1: 40 rows shaped (1 per row instead of 800 per-run calls).
        draw_snapshot(cx_win, initial, colors, &cache, &log);
        let after_first = cache.shape_calls();
        assert_eq!(after_first, 40);

        // Frame 2: unchanged grid (selection + focus change) -> 0 new shapes, 0 rows re-read.
        let sel = Span {
            start: Point { row: 0, col: 0 },
            end: Point { row: 2, col: 10 },
        };
        let rows_before = snaps.rows_read();
        let unchanged = Rc::new(snaps.read(&term, &colors, Some(sel), None, None, false));
        assert_eq!(snaps.rows_read(), rows_before);
        draw_snapshot(cx_win, unchanged, colors, &cache, &log);
        assert_eq!(cache.shape_calls(), after_first);

        // Frame 3: edit 1 row in place -> only that 1 row re-shapes.
        term.write(b"\x1b[1;1H\x1b[31mchanged");
        let updated = Rc::new(snaps.read(&term, &colors, None, None, None, true));
        draw_snapshot(cx_win, updated, colors, &cache, &log);
        assert_eq!(cache.shape_calls(), after_first + 1);
    }

    #[gpui::test]
    fn ime_preedit_shapes_once_and_wide_combining_boxdraw_paint_intact(cx: &mut TestAppContext) {
        let mut term = Terminal::new(40, 4, 100).unwrap();
        term.write("界e\u{301}─\x1b[3Cend\r\nplain".as_bytes());
        // Place focused block cursor on the 'p' of "plain".
        term.write(b"\x1b[2;1H");
        let colors = test_colors();
        let mut snaps = SnapshotCache::new();
        let first = Rc::new(snaps.read(&term, &colors, None, None, None, true));

        let cache = ShapeCache::new();
        let log = PaintLog::default();
        let cx_win = cx.add_empty_window();

        draw_snapshot(cx_win, first, colors, &cache, &log);
        // Row 0: 1 narrow line + 1 wide run ('界'); row 1: 1 narrow line; focused block cursor: 1 ('p').
        let base_shapes = cache.shape_calls();
        assert_eq!(base_shapes, 4);
        assert_eq!(log.borrow()[0], "界e\u{301}─   end");
        assert_eq!(log.borrow()[1], "plain");

        // Redrawing unchanged with focused block cursor must hit both row and cursor caches (0 new shapes).
        let again = Rc::new(snaps.read(&term, &colors, None, None, None, true));
        draw_snapshot(cx_win, again, colors, &cache, &log);
        assert_eq!(cache.shape_calls(), base_shapes);

        // Adding IME preedit must add exactly 1 shape_line call (not 2).
        let with_preedit =
            Rc::new(snaps.read(&term, &colors, None, None, Some("にほんご".into()), true));
        draw_snapshot(cx_win, with_preedit, colors, &cache, &log);
        assert_eq!(cache.shape_calls(), base_shapes + 1);
    }
}
