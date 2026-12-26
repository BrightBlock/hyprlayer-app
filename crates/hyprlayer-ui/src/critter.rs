use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, Div, ElementId, Hsla, IntoElement as _,
    ParentElement as _, Pixels, SharedString, Styled as _, Window, canvas, div, fill, point, px,
    size,
};

use crate::scale::zpx;
use crate::theme::{Critters, Tokens};

pub const SIZE: f32 = 24.0;
const GRID: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Implementer,
    Validator,
    Reviewer,
    Explorer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Eyes {
    Rest,
    Glance,
    Blink,
}

#[derive(Clone, Copy)]
enum Ink {
    Body,
    Shade,
    Glint,
    Outline,
    Dark,
}

type Rect = (u8, u8, u8, u8);

struct Sprite {
    body: &'static [(Ink, &'static [Rect])],
    eyes: &'static [Rect],
    glint: &'static [Rect],
}

const IMPLEMENTER: Sprite = Sprite {
    body: &[
        (Ink::Body, &[(5, 0, 2, 2), (2, 2, 8, 7)]),
        (Ink::Dark, &[(4, 7, 4, 1)]),
        (Ink::Shade, &[(3, 9, 6, 2)]),
    ],
    eyes: &[(3, 4, 2, 2), (7, 4, 2, 2)],
    glint: &[(3, 4, 1, 1), (7, 4, 1, 1)],
};

const VALIDATOR: Sprite = Sprite {
    body: &[
        (
            Ink::Body,
            &[(2, 1, 2, 2), (8, 1, 2, 2), (2, 3, 8, 6), (3, 9, 6, 2)],
        ),
        (Ink::Shade, &[(5, 3, 2, 1)]),
        (Ink::Glint, &[(5, 7, 2, 1)]),
    ],
    eyes: &[(4, 5, 1, 1), (7, 5, 1, 1)],
    glint: &[],
};

const REVIEWER: Sprite = Sprite {
    body: &[
        (Ink::Body, &[(3, 2, 5, 1), (2, 3, 7, 6), (3, 9, 5, 1)]),
        (Ink::Shade, &[(3, 6, 3, 2)]),
        (Ink::Outline, &[(9, 5, 2, 1), (4, 10, 1, 1), (6, 10, 1, 1)]),
    ],
    eyes: &[(6, 4, 1, 1)],
    glint: &[],
};

const EXPLORER: Sprite = Sprite {
    body: &[(
        Ink::Body,
        &[
            (3, 1, 6, 1),
            (2, 2, 8, 8),
            (2, 10, 2, 1),
            (5, 10, 2, 1),
            (8, 10, 2, 1),
        ],
    )],
    eyes: &[(4, 4, 1, 2), (7, 4, 1, 2)],
    glint: &[],
};

impl Role {
    fn sprite(self) -> &'static Sprite {
        match self {
            Self::Implementer => &IMPLEMENTER,
            Self::Validator => &VALIDATOR,
            Self::Reviewer => &REVIEWER,
            Self::Explorer => &EXPLORER,
        }
    }
}

impl Sprite {
    fn layers(&self, eyes: Eyes) -> Vec<(Ink, Rect)> {
        let still = |ink: Ink, rects: &'static [Rect]| rects.iter().map(move |r| (ink, *r));
        let right = |ink: Ink, rects: &'static [Rect]| {
            rects
                .iter()
                .map(move |&(x, y, w, h)| (ink, (x + 1, y, w, h)))
        };
        let body = self.body.iter().flat_map(|(ink, rects)| still(*ink, rects));
        match eyes {
            Eyes::Blink => body.collect(),
            Eyes::Glance if self.glint.is_empty() => {
                body.chain(right(Ink::Dark, self.eyes)).collect()
            }
            Eyes::Glance => body
                .chain(still(Ink::Dark, self.eyes))
                .chain(right(Ink::Glint, self.glint))
                .collect(),
            Eyes::Rest => body
                .chain(still(Ink::Dark, self.eyes))
                .chain(still(Ink::Glint, self.glint))
                .collect(),
        }
    }
}

fn ink_colour(ink: Ink, hue: Hsla, t: &Tokens) -> Hsla {
    let light_theme = t.is_light();
    let (dark, light) = match light_theme {
        true => (t.ink, t.surface),
        false => (t.surface, t.ink),
    };
    match ink {
        Ink::Body => hue,
        Ink::Shade => dark.blend(hue.opacity(0.62)),
        Ink::Glint => light.blend(hue.opacity(0.3)),
        Ink::Outline if light_theme => t.ink_dim,
        Ink::Outline => light,
        Ink::Dark => Critters::eyes(hue, dark, light),
    }
}

pub fn seed(workstream_id: &str) -> usize {
    workstream_id.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    }) as usize
}

fn sprite(role: Role, hue: Hsla, t: &Tokens, eyes: Eyes) -> Div {
    let quads: Vec<(Rect, Hsla)> = role
        .sprite()
        .layers(eyes)
        .into_iter()
        .map(|(ink, rect)| (rect, ink_colour(ink, hue, t)))
        .collect();
    let paint = move |bounds: Bounds<Pixels>, _: (), window: &mut Window, _: &mut App| {
        // WHY: edges land on whole device pixels, or neighbouring quads leave a seam.
        let scale = window.scale_factor();
        let snapped = |edge: Pixels| px((f32::from(edge) * scale).round() / scale);
        let unit = bounds.size.width / GRID;
        let place = |x: u8, y: u8| {
            point(
                snapped(bounds.origin.x + unit * f32::from(x)),
                snapped(bounds.origin.y + unit * f32::from(y)),
            )
        };
        for &((x, y, w, h), colour) in &quads {
            let (from, to) = (place(x, y), place(x + w, y + h));
            let rect = Bounds::new(from, size(to.x - from.x, to.y - from.y));
            window.paint_quad(fill(rect, colour));
        }
    };
    div()
        .flex_none()
        .size(zpx(SIZE))
        .child(canvas(|_, _, _| (), paint).size_full())
}

pub fn critter(role: Role, hue: Hsla, t: &Tokens) -> AnyElement {
    sprite(role, hue, t, Eyes::Rest).into_any_element()
}

const CYCLE: Duration = Duration::from_secs(9);
const STEPS: usize = 45;

fn eyes_at(step: usize) -> Eyes {
    match step % STEPS {
        26..=30 => Eyes::Glance,
        41 => Eyes::Blink,
        _ => Eyes::Rest,
    }
}

pub fn busy(
    id: impl Into<SharedString>,
    role: Role,
    hue: Hsla,
    seed: usize,
    t: &Tokens,
    cx: &App,
) -> AnyElement {
    if cx.reduce_motion() {
        return critter(role, hue, t);
    }
    let t = *t;
    let offset = seed / 8;
    // WHY: steps redraw only when the shared clock ticks, so all busy rows share five a second.
    let clock = Animation::new(CYCLE).repeat_synced().with_steps(STEPS);
    div()
        .flex_none()
        .with_animation(ElementId::Name(id.into()), clock, move |el, at| {
            let step = (at * STEPS as f32).round() as usize;
            el.child(sprite(role, hue, &t, eyes_at(step + offset)))
        })
        .into_any_element()
}
