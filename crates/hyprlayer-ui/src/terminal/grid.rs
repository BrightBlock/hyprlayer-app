use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use gpui::{
    canvas, fill, font, outline, point, px, size, App, Bounds, Font, FontStyle, FontWeight, Hsla,
    IntoElement, Pixels, SharedString, Size, StrikethroughStyle, Styled as _, TextAlign, TextRun,
    UnderlineStyle, Window,
};

use super::boxdraw;
use super::snapshot::{line_text, Colors, CursorShape, Run, Snapshot};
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

/// Each painted row's text, laid by column: what the E2E tier and the drive bridge read back.
pub type PaintLog = Rc<RefCell<Vec<String>>>;

/// The viewport as text runs and background quads. `on_paint` runs after the grid painted,
/// with its bounds: the view registers its input handler there.
pub fn grid(
    snapshot: Rc<Snapshot>,
    colors: Colors,
    metrics: Metrics,
    log: PaintLog,
    on_paint: impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                paint(&snapshot, &colors, &metrics, bounds, &log, window, cx);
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

struct Glyphs<'a> {
    text: &'a str,
    font: Font,
    color: Hsla,
    underline: Option<UnderlineStyle>,
    strike: bool,
    /// Each glyph's forced advance; `None` lays the text out naturally.
    advance: Option<Pixels>,
}

fn shape_and_paint(
    g: Glyphs<'_>,
    m: &Metrics,
    at: gpui::Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let Glyphs {
        text,
        font,
        color,
        underline,
        strike,
        advance,
    } = g;
    let text: SharedString = text.to_string().into();
    let run = TextRun {
        len: text.len(),
        font,
        color,
        background_color: None,
        underline,
        strikethrough: strike.then_some(StrikethroughStyle {
            thickness: px(1.0),
            color: Some(color),
        }),
    };
    let line = window
        .text_system()
        .shape_line(text, m.font_size, &[run], advance);
    let _ = line.paint(at, m.cell.height, TextAlign::Left, None, window, cx);
}

fn paint(
    s: &Snapshot,
    colors: &Colors,
    m: &Metrics,
    bounds: Bounds<Pixels>,
    log: &PaintLog,
    window: &mut Window,
    cx: &mut App,
) {
    let origin = m.place(bounds).origin;
    window.paint_quad(fill(bounds, colors.background));
    for (y, runs) in s.lines.iter().enumerate() {
        for run in runs {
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
    let mut painted = Vec::with_capacity(s.lines.len());
    for (y, runs) in s.lines.iter().enumerate() {
        let y = y as u16;
        let mut drawn: Vec<Run> = Vec::with_capacity(runs.len());
        for run in runs {
            let cell = cell_bounds(m, origin, run.col, y, run.cells);
            if run.boxed {
                boxdraw::paint(&run.text, cell, run.fg, window);
            } else if !run.text.trim().is_empty() || run.underline.is_some() {
                let underline = run.underline.map(|style| UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(run.fg),
                    wavy: style == 3,
                });
                let advance = m.cell.width * if run.wide { 2.0 } else { 1.0 };
                shape_and_paint(
                    Glyphs {
                        text: &run.text,
                        font: text_font(m, run),
                        color: run.fg,
                        underline,
                        strike: run.strike,
                        advance: Some(advance),
                    },
                    m,
                    cell.origin,
                    window,
                    cx,
                );
            }
            drawn.push(run.clone());
        }
        painted.push(line_text(&drawn));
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
                    shape_and_paint(
                        Glyphs {
                            text: &c.text,
                            font: m.font.clone(),
                            color: colors.background,
                            underline: None,
                            strike: false,
                            advance: Some(cell.size.width),
                        },
                        m,
                        cell.origin,
                        window,
                        cx,
                    );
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
                underline: None,
                strikethrough: None,
            };
            let width = window
                .text_system()
                .shape_line(preedit.to_string().into(), m.font_size, &[run], None)
                .width;
            window.paint_quad(fill(
                Bounds::new(
                    cell.origin,
                    size(width.max(cell.size.width), cell.size.height),
                ),
                colors.background,
            ));
            shape_and_paint(
                Glyphs {
                    text: preedit,
                    font: m.font.clone(),
                    color: colors.foreground,
                    underline: Some(UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(colors.foreground),
                        wavy: false,
                    }),
                    strike: false,
                    advance: None,
                },
                m,
                cell.origin,
                window,
                cx,
            );
        }
    }
    *log.borrow_mut() = painted;
}
