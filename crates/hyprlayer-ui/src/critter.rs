//! Pixel critters: 12x12 sprites drawn as crisp quads at an exact 2x, tinted by a workstream's hue.
//! Role and hue are derived at render time, so nothing about them is stored.

use gpui::{canvas, fill, point, px, size, Bounds, Hsla, IntoElement, Pixels, Styled as _, Window};

use crate::scale::zpx;
use crate::theme::Tokens;

/// What an agent does, which picks its sprite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Lead,
    Implementer,
    Validator,
    Reviewer,
    Explorer,
}

/// One of eight hues that stay clear of the status colours (amber, green, red).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hue {
    Teal,
    Cyan,
    Indigo,
    Violet,
    Magenta,
    Pink,
    Coral,
    Steel,
}

const HUES: [Hue; 8] = [
    Hue::Teal,
    Hue::Cyan,
    Hue::Indigo,
    Hue::Violet,
    Hue::Magenta,
    Hue::Pink,
    Hue::Coral,
    Hue::Steel,
];

impl Hue {
    /// A stable pick: FNV-1a of the workstream id, so a workstream keeps its colour across runs.
    pub fn of(workstream_id: &str) -> Self {
        let hash = workstream_id.bytes().fold(0x811c_9dc5_u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        });
        HUES[hash as usize % HUES.len()]
    }

    /// Body, shade and highlight.
    fn rgb(self) -> [u32; 3] {
        match self {
            Self::Teal => [0x3fd3b6, 0x1f8f7b, 0xc9fff3],
            Self::Cyan => [0x5ad1ff, 0x2f8fb5, 0xd4f3ff],
            Self::Indigo => [0x8b8cff, 0x5556c9, 0xdcdcff],
            Self::Violet => [0xb38cff, 0x7a56c9, 0xe6dbff],
            Self::Magenta => [0xe879d9, 0xa94a9c, 0xfbd3f5],
            Self::Pink => [0xff7ac6, 0xc24f93, 0xffd0ea],
            Self::Coral => [0xff8f7a, 0xc9604c, 0xffd3ca],
            Self::Steel => [0x9aa4b2, 0x6b7686, 0xdfe4ea],
        }
    }
}

/// Which colour a rectangle takes.
#[derive(Clone, Copy)]
enum Ink {
    Body,
    Shade,
    Light,
    White,
    Dark,
}

/// A rectangle in sprite pixels: x, y, width, height.
type Rect = (u8, u8, u8, u8);

struct Sprite(&'static [(Ink, &'static [Rect])]);

const LEAD: Sprite = Sprite(&[
    (Ink::Body, &[(1, 1, 5, 4), (6, 1, 5, 4), (1, 5, 10, 5)]),
    (Ink::White, &[(2, 2, 3, 3), (7, 2, 3, 3)]),
    (Ink::Dark, &[(3, 3, 1, 1), (8, 3, 1, 1)]),
    (Ink::Shade, &[(3, 7, 6, 1), (1, 10, 3, 1), (8, 10, 3, 1)]),
    (Ink::White, &[(2, 0, 1, 1), (5, 0, 2, 1), (9, 0, 1, 1)]),
]);

const IMPLEMENTER: Sprite = Sprite(&[
    (Ink::Body, &[(5, 0, 2, 2), (2, 2, 8, 7)]),
    (Ink::Dark, &[(3, 4, 2, 2), (7, 4, 2, 2), (4, 7, 4, 1)]),
    (Ink::Light, &[(3, 4, 1, 1), (7, 4, 1, 1)]),
    (Ink::Shade, &[(3, 9, 6, 2)]),
]);

const VALIDATOR: Sprite = Sprite(&[
    (
        Ink::Body,
        &[(2, 1, 2, 2), (8, 1, 2, 2), (2, 3, 8, 6), (3, 9, 6, 2)],
    ),
    (Ink::Shade, &[(5, 3, 2, 1)]),
    (Ink::Dark, &[(4, 5, 1, 1), (7, 5, 1, 1)]),
    (Ink::Light, &[(5, 7, 2, 1)]),
]);

const REVIEWER: Sprite = Sprite(&[
    (Ink::Body, &[(3, 2, 5, 1), (2, 3, 7, 6), (3, 9, 5, 1)]),
    (Ink::Shade, &[(3, 6, 3, 2)]),
    (Ink::White, &[(9, 5, 2, 1), (4, 10, 1, 1), (6, 10, 1, 1)]),
    (Ink::Dark, &[(6, 4, 1, 1)]),
]);

const EXPLORER: Sprite = Sprite(&[
    (
        Ink::Body,
        &[
            (3, 1, 6, 1),
            (2, 2, 8, 8),
            (2, 10, 2, 1),
            (5, 10, 2, 1),
            (8, 10, 2, 1),
        ],
    ),
    (Ink::Dark, &[(4, 4, 1, 2), (7, 4, 1, 2)]),
]);

impl Role {
    fn sprite(self) -> &'static Sprite {
        match self {
            Self::Lead => &LEAD,
            Self::Implementer => &IMPLEMENTER,
            Self::Validator => &VALIDATOR,
            Self::Reviewer => &REVIEWER,
            Self::Explorer => &EXPLORER,
        }
    }
}

const WHITE: Hsla = Hsla {
    h: 0.0,
    s: 0.0,
    l: 0.93,
    a: 1.0,
};
const DARK: Hsla = Hsla {
    h: 0.667,
    s: 0.06,
    l: 0.07,
    a: 1.0,
};

fn hex(rgb: u32) -> Hsla {
    gpui::rgb(rgb).into()
}

/// The Lead wears neutral ink instead of a workstream hue.
fn colours(role: Role, hue: Hue, t: Tokens) -> [Hsla; 3] {
    match role {
        Role::Lead => [t.ink, t.ink_dim, t.ink],
        _ => hue.rgb().map(hex),
    }
}

/// The colour a selected row's bar and tint take: the body hue, or the Lead's ink.
pub fn accent(role: Role, hue: Hue, t: Tokens) -> Hsla {
    colours(role, hue, t)[0]
}

/// `edge`, rounded to a whole device pixel so neighbouring rectangles never leave a seam.
fn snapped(edge: Pixels, scale: f32) -> Pixels {
    px((f32::from(edge) * scale).round() / scale)
}

/// A 24px critter: the 12x12 sprite at 2x, no border and no tile.
pub fn critter(role: Role, hue: Hue, t: Tokens) -> impl IntoElement {
    let palette = colours(role, hue, t);
    let sprite = role.sprite();
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let scale = window.scale_factor();
            let unit = bounds.size.width / 12.0;
            let place = |x: u8, y: u8| {
                point(
                    snapped(bounds.origin.x + unit * f32::from(x), scale),
                    snapped(bounds.origin.y + unit * f32::from(y), scale),
                )
            };
            for (ink, rects) in sprite.0 {
                let colour = match ink {
                    Ink::Body => palette[0],
                    Ink::Shade => palette[1],
                    Ink::Light => palette[2],
                    Ink::White => WHITE,
                    Ink::Dark => DARK,
                };
                for &(x, y, w, h) in *rects {
                    let (from, to) = (place(x, y), place(x + w, y + h));
                    let rect = Bounds::new(from, size(to.x - from.x, to.y - from.y));
                    window.paint_quad(fill(rect, colour));
                }
            }
        },
    )
    .size(zpx(24.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workstream_keeps_its_hue() {
        assert_eq!(Hue::of("ws-1"), Hue::of("ws-1"));
    }

    #[test]
    fn hues_spread_over_the_palette() {
        let seen: std::collections::HashSet<_> = (0..64)
            .map(|n| format!("{:?}", Hue::of(&format!("workstream-{n}"))))
            .collect();
        assert!(seen.len() >= 6, "{seen:?}");
    }

    #[test]
    fn every_sprite_fits_its_grid() {
        for role in [
            Role::Lead,
            Role::Implementer,
            Role::Validator,
            Role::Reviewer,
            Role::Explorer,
        ] {
            for (_, rects) in role.sprite().0 {
                for &(x, y, w, h) in *rects {
                    assert!(x + w <= 12 && y + h <= 12, "{role:?}");
                }
            }
        }
    }
}
