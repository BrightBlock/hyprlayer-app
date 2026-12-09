//! Box-drawing and block glyphs as geometry: a font's glyphs leave gaps between cells.

use gpui::{fill, point, px, size, Bounds, Hsla, PathBuilder, Pixels, Point, Window};

/// U+2500..U+257F as left, right, up, down weights: 0 none, 1 light, 2 heavy, 3 double.
/// Dashes are drawn solid; `-` marks the arcs and diagonals, drawn as paths.
const LINES: &str =
    "1100 2200 0011 0022 1100 2200 0011 0022 1100 2200 0011 0022 0101 0201 0102 0202 \
1001 2001 1002 2002 0110 0210 0120 0220 1010 2010 1020 2020 0111 0211 0121 0112 \
0122 0221 0212 0222 1011 2011 1021 1012 1022 2021 2012 2022 1101 2101 1201 2201 \
1102 2102 1202 2202 1110 2110 1210 2210 1120 2120 1220 2220 1111 2111 1211 2211 \
1121 1112 1122 2121 1221 2112 1212 2221 2212 2122 1222 2222 1100 2200 0011 0022 \
3300 0033 0301 0103 0303 3001 1003 3003 0310 0130 0330 3010 1030 3030 0311 0133 \
0333 3011 1033 3033 3301 1103 3303 3310 1130 3330 3311 1133 3333 ---- ---- ---- \
---- ---- ---- ---- 1000 0010 0100 0001 2000 0020 0200 0002 1200 0012 2100 0021";

const WEIGHTS: [Option<[u8; 4]>; 128] = parse_weights(LINES.as_bytes());

const fn parse_weights(bytes: &[u8]) -> [Option<[u8; 4]>; 128] {
    assert!(bytes.len() == 128 * 5 - 1);
    let mut table = [None; 128];
    let mut i = 0;
    while i < 128 {
        let at = i * 5;
        if bytes[at] != b'-' {
            table[i] = Some([
                bytes[at] - b'0',
                bytes[at + 1] - b'0',
                bytes[at + 2] - b'0',
                bytes[at + 3] - b'0',
            ]);
        }
        i += 1;
    }
    table
}

fn weights(c: char) -> Option<[u8; 4]> {
    let i = (c as u32).checked_sub(0x2500)? as usize;
    *WEIGHTS.get(i)?
}

fn single(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

pub fn draws(text: &str) -> bool {
    single(text).is_some_and(|c| matches!(c as u32, 0x2500..=0x259f))
}

pub fn paint(text: &str, cell: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let Some(c) = single(text) else { return };
    let code = c as u32;
    if let Some(w) = weights(c) {
        return lines(w, cell, color, window);
    }
    match code {
        0x256d..=0x2570 => arc(code, cell, color, window),
        0x2571..=0x2573 => diagonal(code, cell, color, window),
        0x2580..=0x259f => block(code, cell, color, window),
        _ => {}
    }
}

fn light(cell: Bounds<Pixels>) -> Pixels {
    (cell.size.width / 8.0).max(px(1.0)).round()
}

fn rect(window: &mut Window, origin: Point<Pixels>, w: Pixels, h: Pixels, color: Hsla) {
    window.paint_quad(fill(Bounds::new(origin, size(w, h)), color));
}

fn lines([l, r, u, d]: [u8; 4], cell: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let t = light(cell);
    let (x0, y0) = (cell.origin.x, cell.origin.y);
    let (w, h) = (cell.size.width, cell.size.height);
    let (cx, cy) = (x0 + (w / 2.0).floor(), y0 + (h / 2.0).floor());
    let thick = |weight: u8| if weight == 2 { t * 2.0 } else { t };
    // Each arm runs from past the centre to the cell's edge, so arms of any weight meet.
    let reach = |weight: u8| thick(weight) / 2.0 + if weight == 3 { t } else { px(0.0) };
    let horizontal = |window: &mut Window, from: Pixels, to: Pixels, weight: u8| {
        let k = thick(weight);
        let ys: &[Pixels] = if weight == 3 { &[-t, t] } else { &[px(0.0)] };
        for &dy in ys {
            rect(window, point(from, cy + dy - k / 2.0), to - from, k, color);
        }
    };
    let vertical = |window: &mut Window, from: Pixels, to: Pixels, weight: u8| {
        let k = thick(weight);
        let xs: &[Pixels] = if weight == 3 { &[-t, t] } else { &[px(0.0)] };
        for &dx in xs {
            rect(window, point(cx + dx - k / 2.0, from), k, to - from, color);
        }
    };
    let span = reach(u.max(d));
    if l > 0 {
        horizontal(window, x0, cx + span, l);
    }
    if r > 0 {
        horizontal(window, cx - span, x0 + w, r);
    }
    let span = reach(l.max(r));
    if u > 0 {
        vertical(window, y0, cy + span, u);
    }
    if d > 0 {
        vertical(window, cy - span, y0 + h, d);
    }
}

/// ╭ ╮ ╯ ╰: a quarter circle from the edge midpoints, centred on the cell's corner.
fn arc(code: u32, cell: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let t = light(cell);
    let (x0, y0) = (cell.origin.x, cell.origin.y);
    let (w, h) = (cell.size.width, cell.size.height);
    let (cx, cy) = (x0 + (w / 2.0).floor(), y0 + (h / 2.0).floor());
    let radius = (w / 2.0).min(h / 2.0);
    // The two arms the corner joins, as (horizontal end, vertical end).
    let (hx, vy) = match code {
        0x256d => (x0 + w, y0 + h),
        0x256e => (x0, y0 + h),
        0x256f => (x0, y0),
        _ => (x0 + w, y0),
    };
    let sx = if hx > cx { 1.0 } else { -1.0 };
    let sy = if vy > cy { 1.0 } else { -1.0 };
    let mut path = PathBuilder::stroke(t);
    path.move_to(point(hx, cy));
    path.line_to(point(cx + radius * sx, cy));
    path.curve_to(point(cx, cy + radius * sy), point(cx, cy));
    path.line_to(point(cx, vy));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn diagonal(code: u32, cell: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let (x0, y0) = (cell.origin.x, cell.origin.y);
    let (x1, y1) = (x0 + cell.size.width, y0 + cell.size.height);
    let mut path = PathBuilder::stroke(light(cell));
    if code != 0x2572 {
        path.move_to(point(x1, y0));
        path.line_to(point(x0, y1));
    }
    if code != 0x2571 {
        path.move_to(point(x0, y0));
        path.line_to(point(x1, y1));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn block(code: u32, cell: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let (x0, y0) = (cell.origin.x, cell.origin.y);
    let (w, h) = (cell.size.width, cell.size.height);
    let eighth = |n: u32| n as f32 / 8.0;
    match code {
        0x2580 => rect(window, cell.origin, w, h / 2.0, color),
        0x2581..=0x2588 => {
            let part = h * eighth(code - 0x2580);
            rect(window, point(x0, y0 + h - part), w, part, color);
        }
        0x2589..=0x258f => rect(window, cell.origin, w * eighth(0x2590 - code), h, color),
        0x2590 => rect(window, point(x0 + w / 2.0, y0), w / 2.0, h, color),
        0x2591..=0x2593 => {
            let mut shade = color;
            shade.a *= (code - 0x2590) as f32 / 4.0;
            rect(window, cell.origin, w, h, shade);
        }
        0x2594 => rect(window, cell.origin, w, h / 8.0, color),
        0x2595 => rect(window, point(x0 + w * 7.0 / 8.0, y0), w / 8.0, h, color),
        _ => {
            // Quadrants as upper-left, upper-right, lower-left, lower-right bits.
            let bits: u8 = match code {
                0x2596 => 0b0010,
                0x2597 => 0b0001,
                0x2598 => 0b1000,
                0x2599 => 0b1011,
                0x259a => 0b1001,
                0x259b => 0b1110,
                0x259c => 0b1101,
                0x259d => 0b0100,
                0x259e => 0b0110,
                _ => 0b0111,
            };
            let (hw, hh) = (w / 2.0, h / 2.0);
            for (bit, dx, dy) in [(8, 0.0, 0.0), (4, 1.0, 0.0), (2, 0.0, 1.0), (1, 1.0, 1.0)] {
                if bits & bit != 0 {
                    rect(window, point(x0 + hw * dx, y0 + hh * dy), hw, hh, color);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_table_matches_lines_spec_for_all_box_drawing_codepoints() {
        let tokens: Vec<&str> = LINES.split_whitespace().collect();
        assert_eq!(tokens.len(), 128);
        for (i, token) in tokens.iter().enumerate() {
            let c = char::from_u32(0x2500 + i as u32).unwrap();
            let b = token.as_bytes();
            let expected =
                (b[0] != b'-').then(|| [b[0] - b'0', b[1] - b'0', b[2] - b'0', b[3] - b'0']);
            assert_eq!(weights(c), expected, "mismatch at U+{:04X}", c as u32);
        }
        assert_eq!(weights('a'), None);
        assert_eq!(weights('\u{24ff}'), None);
        assert_eq!(weights('\u{2580}'), None);
    }
}
