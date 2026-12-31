use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, Corners, Div, ElementId, Global, Hsla,
    IntoElement, ParentElement as _, Pixels, RenderImage, RenderOnce, SharedString, Styled as _,
    Window, canvas, div, fill, point, px, size,
};
use image::imageops::{self, FilterType};
use image::{Frame, GrayImage, ImageFormat, RgbaImage};

use crate::scale::{device_pixels, zpx};
use crate::theme::{self, Critters, Tokens};

pub const SIZE: f32 = 24.0;
pub const SCIFI_SIZE: f32 = 32.0;
pub const FULL_SIZE: f32 = 112.0;
const GRID: f32 = 12.0;

const CYCLE: Duration = Duration::from_secs(9);
const STEPS: usize = 45;
const STEP_MS: u64 = 200;
const HANDS_DROPS: [f32; 4] = [10.0, 5.0, 2.0, 0.0];
const HANDS_DURATION: Duration = Duration::from_millis(STEP_MS * 3);
const BEAM_OPACITY: [f32; 4] = [0.88, 0.62, 0.38, 0.18];
const BEAM_HALF_AT_EYE: f32 = 1.0;
const BEAM_HALF_GROW: f32 = 0.5;
const BEAM_SUBSAMPLES: u32 = 8;
const MAX_CACHED: usize = 512;
const MAX_BASE_CACHED: usize = 64;

const BUSY_TILT_HALF: [i8; STEPS] = [
    0, 0, 0, 0, 0, 0, 0, 0, -1, -2, -3, -4, -5, -6, -6, -6, -6, -6, -6, -4, -2, 0, 0, 0, 0, 0, 0,
    2, 4, 6, 6, 6, 6, 6, 6, 6, 5, 4, 3, 2, 1, 0, 0, 0, 0,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Set {
    #[default]
    Classic,
    SciFi,
}

impl Set {
    pub fn id(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::SciFi => "sci-fi",
        }
    }

    pub fn box_size(self) -> f32 {
        match self {
            Self::Classic => SIZE,
            Self::SciFi => SCIFI_SIZE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Implementer,
    Validator,
    Reviewer,
    Explorer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pose {
    Rest,
    Busy,
    NeedsYou,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandsRise {
    pub seq: u64,
    pub started_at: Instant,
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

    fn beam_from(self) -> (f32, f32) {
        match self {
            Self::Implementer => (21.56, 16.22),
            Self::Validator => (22.89, 15.22),
            Self::Reviewer => (22.44, 15.22),
            Self::Explorer => (22.3, 14.97),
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

pub fn preview(set: Set, role: Role, hue: Hsla, t: &Tokens) -> AnyElement {
    match set {
        Set::Classic => critter(role, hue, t),
        Set::SciFi => {
            SciFiCritter::new(role, Variant::Rest, hue, t.is_light(), SCIFI_SIZE).into_any_element()
        }
    }
}

pub fn full(role: Role, hue: Hsla, t: &Tokens) -> AnyElement {
    SciFiCritter::new(role, Variant::Full, hue, t.is_light(), FULL_SIZE).into_any_element()
}

pub struct SidebarSpec<'a> {
    pub set: Set,
    pub id: SharedString,
    pub role: Role,
    pub pose: Pose,
    pub hue: Hsla,
    pub seed: usize,
    pub rise: Option<HandsRise>,
    pub tokens: &'a Tokens,
}

pub fn sidebar(spec: SidebarSpec<'_>, cx: &App) -> AnyElement {
    match spec.set {
        Set::Classic => match spec.pose {
            Pose::Busy => busy(spec.id, spec.role, spec.hue, spec.seed, spec.tokens, cx),
            Pose::Rest | Pose::NeedsYou | Pose::Failed => critter(spec.role, spec.hue, spec.tokens),
        },
        Set::SciFi => scifi_sidebar(spec, cx),
    }
}

fn scifi_sidebar(spec: SidebarSpec<'_>, cx: &App) -> AnyElement {
    let light = spec.tokens.is_light();
    let (role, hue) = (spec.role, spec.hue);
    let still =
        |variant| SciFiCritter::new(role, variant, hue, light, SCIFI_SIZE).into_any_element();
    match spec.pose {
        Pose::Rest => still(Variant::Rest),
        Pose::Failed => still(Variant::Failed),
        Pose::Busy if cx.reduce_motion() => still(Variant::Busy(0)),
        Pose::Busy => {
            let offset = spec.seed / 8;
            // WHY: steps redraw only when the shared clock ticks, so all busy rows share five a second.
            let clock = Animation::new(CYCLE).repeat_synced().with_steps(STEPS);
            div()
                .flex_none()
                .with_animation(ElementId::Name(spec.id), clock, move |el, at| {
                    let step = (at * STEPS as f32).round() as usize;
                    let tilt = BUSY_TILT_HALF[(step + offset) % STEPS];
                    el.child(SciFiCritter::new(
                        role,
                        Variant::Busy(tilt),
                        hue,
                        light,
                        SCIFI_SIZE,
                    ))
                })
                .into_any_element()
        }
        Pose::NeedsYou if cx.reduce_motion() => still(Variant::NeedsYou(3)),
        Pose::NeedsYou => {
            let Some(rise) = spec.rise else {
                return still(Variant::NeedsYou(3));
            };
            let elapsed = rise.started_at.elapsed();
            if elapsed >= HANDS_DURATION {
                return still(Variant::NeedsYou(3));
            }
            let initial = (elapsed.as_millis() / u128::from(STEP_MS)).min(3) as usize;
            let remaining_steps = 3 - initial;
            let remaining = HANDS_DURATION
                .saturating_sub(elapsed)
                .max(Duration::from_millis(1));
            let anim = Animation::new(remaining).with_steps(remaining_steps);
            let anim_id = SharedString::from(format!("{}:hands:{}", spec.id, rise.seq));
            let started_at = rise.started_at;
            div()
                .flex_none()
                .with_animation(ElementId::Name(anim_id), anim, move |el, at| {
                    let from_anim = (initial as f32 + at * remaining_steps as f32)
                        .round()
                        .min(3.0) as u8;
                    let from_wall =
                        (started_at.elapsed().as_millis() / u128::from(STEP_MS)).min(3) as u8;
                    let step = from_anim.max(from_wall);
                    el.child(SciFiCritter::new(
                        role,
                        Variant::NeedsYou(step),
                        hue,
                        light,
                        SCIFI_SIZE,
                    ))
                })
                .into_any_element()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Part {
    Rest,
    Busy,
    NeedsYou,
    Hands,
    Failed,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Variant {
    Rest,
    Failed,
    Busy(i8),
    NeedsYou(u8),
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    role: Role,
    variant: Variant,
    hue: [u8; 3],
    light: bool,
    device_px: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct BaseKey {
    role: Role,
    part: Part,
    hue: [u8; 3],
    light: bool,
    device_px: u32,
}

struct DecodedPair {
    armour: RgbaImage,
    light: GrayImage,
}

#[derive(Default)]
struct CritterCache {
    theme_gen: u64,
    scale_bits: u32,
    rem_bits: u32,
    images: HashMap<CacheKey, Arc<RenderImage>>,
    order: VecDeque<CacheKey>,
    bases: HashMap<BaseKey, RgbaImage>,
    base_order: VecDeque<BaseKey>,
    sources_light: Option<bool>,
    sources: HashMap<(Role, Part), DecodedPair>,
    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
    hits: u64,
    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
    misses: u64,
    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
    drops: u64,
}

impl Global for CritterCache {}

impl CritterCache {
    fn clear_images(&mut self, window: &mut Window) {
        if self.images.is_empty() && self.bases.is_empty() {
            return;
        }
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        {
            self.drops += self.images.len() as u64;
        }
        for (_, image) in self.images.drain() {
            let _ = window.drop_image(image);
        }
        self.order.clear();
        self.bases.clear();
        self.base_order.clear();
    }

    fn sync_env(&mut self, theme_gen: u64, scale_bits: u32, rem_bits: u32, window: &mut Window) {
        if self.theme_gen != theme_gen || self.scale_bits != scale_bits || self.rem_bits != rem_bits
        {
            self.clear_images(window);
            self.theme_gen = theme_gen;
            self.scale_bits = scale_bits;
            self.rem_bits = rem_bits;
        }
    }

    fn source(&mut self, light: bool, role: Role, part: Part) -> &DecodedPair {
        if self.sources_light != Some(light) {
            self.sources.clear();
            self.sources_light = Some(light);
        }
        self.sources.entry((role, part)).or_insert_with(|| {
            let (armour_bytes, light_bytes) = embedded_pair(light, role, part);
            let armour = image::load_from_memory_with_format(armour_bytes, ImageFormat::Png)
                .expect("embedded critter armour PNG")
                .into_rgba8();
            let light = image::load_from_memory_with_format(light_bytes, ImageFormat::Png)
                .expect("embedded critter light PNG")
                .into_luma8();
            DecodedPair { armour, light }
        })
    }

    fn resized_base(&mut self, key: BaseKey, tint: [u8; 3]) -> RgbaImage {
        if let Some(found) = self.bases.get(&key) {
            return found.clone();
        }
        let lit = {
            let pair = self.source(key.light, key.role, key.part);
            apply_light(&pair.armour, &pair.light, tint)
        };
        let fitted = fit_premultiplied(lit, key.device_px);
        while self.bases.len() >= MAX_BASE_CACHED {
            let Some(old) = self.base_order.pop_front() else {
                break;
            };
            self.bases.remove(&old);
        }
        self.base_order.push_back(key);
        self.bases.insert(key, fitted.clone());
        fitted
    }

    fn get_or_build(
        &mut self,
        key: CacheKey,
        theme_gen: u64,
        scale_bits: u32,
        rem_bits: u32,
        window: &mut Window,
    ) -> Arc<RenderImage> {
        self.sync_env(theme_gen, scale_bits, rem_bits, window);
        if let Some(found) = self.images.get(&key) {
            #[cfg(any(debug_assertions, feature = "drive-bridge"))]
            {
                self.hits += 1;
            }
            return found.clone();
        }
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        {
            self.misses += 1;
        }
        let tint = tint_rgb(key.hue, key.light);
        let base_key = |part| BaseKey {
            role: key.role,
            part,
            hue: key.hue,
            light: key.light,
            device_px: key.device_px,
        };
        let rgba = match key.variant {
            Variant::Rest => self.resized_base(base_key(Part::Rest), tint),
            Variant::Failed => self.resized_base(base_key(Part::Failed), tint),
            Variant::Full => self.resized_base(base_key(Part::Full), tint),
            Variant::Busy(tilt_half) => {
                let mut out = self.resized_base(base_key(Part::Busy), tint);
                composite_beam(&mut out, key.role, tint, f32::from(tilt_half) * 0.5);
                out
            }
            Variant::NeedsYou(drop_step) => {
                let hands = self.resized_base(base_key(Part::Hands), tint);
                let body = self.resized_base(base_key(Part::NeedsYou), tint);
                let drop = HANDS_DROPS[usize::from(drop_step.min(3))];
                let dy = (drop * key.device_px as f32 / SCIFI_SIZE).round() as i32;
                let mut out = RgbaImage::new(key.device_px, key.device_px);
                alpha_composite(&mut out, &hands, dy);
                alpha_composite(&mut out, &body, 0);
                out
            }
        };
        let image = to_render_image(rgba);
        while self.images.len() >= MAX_CACHED {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.images.remove(&oldest) {
                #[cfg(any(debug_assertions, feature = "drive-bridge"))]
                {
                    self.drops += 1;
                }
                let _ = window.drop_image(evicted);
            }
        }
        self.order.push_back(key);
        self.images.insert(key, image.clone());
        image
    }
}

pub fn sync_cache(keep_scifi: bool, window: &mut Window, cx: &mut App) {
    if !cx.has_global::<CritterCache>() {
        return;
    }
    let theme_gen = theme::generation(cx);
    let scale_bits = window.scale_factor().to_bits();
    let rem_bits = f32::from(window.rem_size()).to_bits();
    let cache = cx.global_mut::<CritterCache>();
    if !keep_scifi {
        cache.clear_images(window);
        cache.sources.clear();
        cache.sources_light = None;
        return;
    }
    cache.sync_env(theme_gen, scale_bits, rem_bits, window);
}

pub fn cache_dump(cx: &App) -> serde_json::Value {
    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
    {
        let Some(cache) = cx.try_global::<CritterCache>() else {
            return serde_json::json!({
                "entries": 0,
                "bases": 0,
                "hits": 0,
                "misses": 0,
                "drops": 0,
            });
        };
        serde_json::json!({
            "entries": cache.images.len(),
            "bases": cache.bases.len(),
            "hits": cache.hits,
            "misses": cache.misses,
            "drops": cache.drops,
        })
    }
    #[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
    {
        let _ = cx;
        serde_json::Value::Null
    }
}

#[derive(IntoElement)]
struct SciFiCritter {
    role: Role,
    variant: Variant,
    hue: [u8; 3],
    light: bool,
    box_px: f32,
}

impl SciFiCritter {
    fn new(role: Role, variant: Variant, hue: Hsla, light: bool, box_px: f32) -> Self {
        let rgb = hue.to_rgb();
        let byte = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
        Self {
            role,
            variant,
            hue: [byte(rgb.r), byte(rgb.g), byte(rgb.b)],
            light,
            box_px,
        }
    }
}

impl RenderOnce for SciFiCritter {
    fn render(self, window: &mut Window, cx: &mut App) -> impl gpui::IntoElement {
        let scale = window.scale_factor();
        let rem = window.rem_size();
        let device = device_pixels(zpx(self.box_px).to_pixels(rem), window) as u32;
        let theme_gen = theme::generation(cx);
        let key = CacheKey {
            role: self.role,
            variant: self.variant,
            hue: self.hue,
            light: self.light,
            device_px: device,
        };
        let image = cx.default_global::<CritterCache>().get_or_build(
            key,
            theme_gen,
            scale.to_bits(),
            f32::from(rem).to_bits(),
            window,
        );
        let side = px(device as f32 / scale);
        let paint = move |bounds: Bounds<Pixels>, _: (), window: &mut Window, _: &mut App| {
            // WHY: snap to whole device pixels so 1:1 device-sized robot images never bilinear-blur.
            let snapped = point(
                px((f32::from(bounds.origin.x) * scale).round() / scale),
                px((f32::from(bounds.origin.y) * scale).round() / scale),
            );
            let rect = Bounds::new(snapped, size(side, side));
            let _ = window.paint_image(rect, rect, Corners::default(), image, 0, false);
        };
        div()
            .flex_none()
            .size(side)
            .child(canvas(|_, _, _| (), paint).size_full())
    }
}

fn tint_rgb(hue: [u8; 3], light_mode: bool) -> [u8; 3] {
    let (r, g, b) = (
        f32::from(hue[0]) / 255.0,
        f32::from(hue[1]) / 255.0,
        f32::from(hue[2]) / 255.0,
    );
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let s = if max == 0.0 { 0.0 } else { delta / max };
    let h = if delta == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / delta).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };
    let (s2, v2) = match light_mode {
        false => ((s * 1.55).min(1.0), 1.0),
        true => ((s * 1.45).min(1.0), max * 0.95),
    };
    let (r2, g2, b2) = hsv_to_rgb(h, s2, v2);
    [
        (r2 * 255.0).round().clamp(0.0, 255.0) as u8,
        (g2 * 255.0).round().clamp(0.0, 255.0) as u8,
        (b2 * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    if s == 0.0 {
        return (v, v, v);
    }
    let sector = (h * 6.0).floor();
    let f = h * 6.0 - sector;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match (sector as i32).rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

fn apply_light(armour: &RgbaImage, light: &GrayImage, tint: [u8; 3]) -> RgbaImage {
    let mut out = armour.clone();
    for (pixel, luma) in out.pixels_mut().zip(light.pixels()) {
        let v = u32::from(luma.0[0]);
        if v == 0 {
            continue;
        }
        for ch in 0..3 {
            let add = ((v * u32::from(tint[ch]) + 127) / 255) as u8;
            pixel.0[ch] = pixel.0[ch].saturating_add(add);
        }
    }
    out
}

fn fit_premultiplied(mut source: RgbaImage, side: u32) -> RgbaImage {
    let side = side.max(1);
    for pixel in source.pixels_mut() {
        let alpha = u16::from(pixel.0[3]);
        for ch in &mut pixel.0[..3] {
            *ch = ((u16::from(*ch) * alpha + 127) / 255) as u8;
        }
    }
    let mut scaled = imageops::resize(&source, side, side, FilterType::Lanczos3);
    for pixel in scaled.pixels_mut() {
        let alpha = u32::from(pixel.0[3]);
        for ch in &mut pixel.0[..3] {
            *ch = (u32::from(*ch) * 255 + alpha / 2)
                .checked_div(alpha)
                .map_or(0, |v| v.min(255) as u8);
        }
    }
    scaled
}

fn alpha_composite(dst: &mut RgbaImage, src: &RgbaImage, dy: i32) {
    let (w, h) = dst.dimensions();
    for sy in 0..src.height() {
        let ty = sy as i32 + dy;
        if ty < 0 || ty >= h as i32 {
            continue;
        }
        let ty = ty as u32;
        for sx in 0..src.width().min(w) {
            let sp = src.get_pixel(sx, sy).0;
            let sa = f32::from(sp[3]) / 255.0;
            if sa == 0.0 {
                continue;
            }
            let dp = dst.get_pixel_mut(sx, ty);
            let da = f32::from(dp.0[3]) / 255.0;
            let out_a = sa + da * (1.0 - sa);
            if out_a <= 0.0 {
                dp.0 = [0, 0, 0, 0];
                continue;
            }
            let inv = 1.0 - sa;
            for ch in 0..3 {
                let num = f32::from(sp[ch]) * sa + f32::from(dp.0[ch]) * da * inv;
                dp.0[ch] = (num / out_a).round().clamp(0.0, 255.0) as u8;
            }
            dp.0[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn composite_beam(dst: &mut RgbaImage, role: Role, colour: [u8; 3], tilt: f32) {
    let side = dst.width();
    let (x0, y0) = role.beam_from();
    let length = SCIFI_SIZE - x0;
    let inv_side = SCIFI_SIZE / side as f32;
    let inv_sub = 1.0 / BEAM_SUBSAMPLES as f32;
    let sub_area = (BEAM_SUBSAMPLES * BEAM_SUBSAMPLES) as f32;
    let start_x = ((x0 * side as f32 / SCIFI_SIZE).floor().max(0.0) as u32).min(side);
    let max_reach = BEAM_HALF_AT_EYE + BEAM_HALF_GROW * length + tilt.abs() + inv_side;
    for py in 0..side {
        let ly_mid = (py as f32 + 0.5) * inv_side;
        if (ly_mid - y0).abs() > max_reach {
            continue;
        }
        for px_x in start_x..side {
            let mut sum_alpha = 0.0f32;
            for sub_y in 0..BEAM_SUBSAMPLES {
                let ly = (py as f32 + (sub_y as f32 + 0.5) * inv_sub) * inv_side;
                for sub_x in 0..BEAM_SUBSAMPLES {
                    let lx = (px_x as f32 + (sub_x as f32 + 0.5) * inv_sub) * inv_side;
                    let d = lx - x0;
                    if d < 0.0 || d >= length {
                        continue;
                    }
                    let middle = y0 + tilt * d / length;
                    let half = BEAM_HALF_AT_EYE + BEAM_HALF_GROW * d;
                    if (ly - middle).abs() <= half {
                        let band = ((d * 4.0 / length) as usize).min(3);
                        sum_alpha += BEAM_OPACITY[band];
                    }
                }
            }
            if sum_alpha <= 0.0 {
                continue;
            }
            let sa = sum_alpha / sub_area;
            let dp = dst.get_pixel_mut(px_x, py);
            let da = f32::from(dp.0[3]) / 255.0;
            let out_a = sa + da * (1.0 - sa);
            if out_a <= 0.0 {
                continue;
            }
            let inv = 1.0 - sa;
            for ch in 0..3 {
                let num = f32::from(colour[ch]) * sa + f32::from(dp.0[ch]) * da * inv;
                dp.0[ch] = (num / out_a).round().clamp(0.0, 255.0) as u8;
            }
            dp.0[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn to_render_image(mut rgba: RgbaImage) -> Arc<RenderImage> {
    // WHY: gpui::RenderImage reads BGRA pixels while the image crate produces RGBA.
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![Frame::new(rgba)]))
}

macro_rules! pair {
    ($mode:literal, $name:literal) => {
        (
            include_bytes!(concat!("../assets/critters/", $mode, "/", $name, ".png")),
            include_bytes!(concat!(
                "../assets/critters/",
                $mode,
                "/",
                $name,
                ".light.png"
            )),
        )
    };
}

fn embedded_pair(light: bool, role: Role, part: Part) -> (&'static [u8], &'static [u8]) {
    match (light, role, part) {
        (false, Role::Implementer, Part::Rest) => pair!("dark", "implementer-rest"),
        (false, Role::Implementer, Part::Busy) => pair!("dark", "implementer-busy"),
        (false, Role::Implementer, Part::NeedsYou) => pair!("dark", "implementer-needs_you"),
        (false, Role::Implementer, Part::Hands) => pair!("dark", "implementer-hands"),
        (false, Role::Implementer, Part::Failed) => pair!("dark", "implementer-failed"),
        (false, Role::Implementer, Part::Full) => pair!("dark", "implementer-full"),
        (false, Role::Validator, Part::Rest) => pair!("dark", "validator-rest"),
        (false, Role::Validator, Part::Busy) => pair!("dark", "validator-busy"),
        (false, Role::Validator, Part::NeedsYou) => pair!("dark", "validator-needs_you"),
        (false, Role::Validator, Part::Hands) => pair!("dark", "validator-hands"),
        (false, Role::Validator, Part::Failed) => pair!("dark", "validator-failed"),
        (false, Role::Validator, Part::Full) => pair!("dark", "validator-full"),
        (false, Role::Reviewer, Part::Rest) => pair!("dark", "reviewer-rest"),
        (false, Role::Reviewer, Part::Busy) => pair!("dark", "reviewer-busy"),
        (false, Role::Reviewer, Part::NeedsYou) => pair!("dark", "reviewer-needs_you"),
        (false, Role::Reviewer, Part::Hands) => pair!("dark", "reviewer-hands"),
        (false, Role::Reviewer, Part::Failed) => pair!("dark", "reviewer-failed"),
        (false, Role::Reviewer, Part::Full) => pair!("dark", "reviewer-full"),
        (false, Role::Explorer, Part::Rest) => pair!("dark", "explorer-rest"),
        (false, Role::Explorer, Part::Busy) => pair!("dark", "explorer-busy"),
        (false, Role::Explorer, Part::NeedsYou) => pair!("dark", "explorer-needs_you"),
        (false, Role::Explorer, Part::Hands) => pair!("dark", "explorer-hands"),
        (false, Role::Explorer, Part::Failed) => pair!("dark", "explorer-failed"),
        (false, Role::Explorer, Part::Full) => pair!("dark", "explorer-full"),
        (true, Role::Implementer, Part::Rest) => pair!("light", "implementer-rest"),
        (true, Role::Implementer, Part::Busy) => pair!("light", "implementer-busy"),
        (true, Role::Implementer, Part::NeedsYou) => pair!("light", "implementer-needs_you"),
        (true, Role::Implementer, Part::Hands) => pair!("light", "implementer-hands"),
        (true, Role::Implementer, Part::Failed) => pair!("light", "implementer-failed"),
        (true, Role::Implementer, Part::Full) => pair!("light", "implementer-full"),
        (true, Role::Validator, Part::Rest) => pair!("light", "validator-rest"),
        (true, Role::Validator, Part::Busy) => pair!("light", "validator-busy"),
        (true, Role::Validator, Part::NeedsYou) => pair!("light", "validator-needs_you"),
        (true, Role::Validator, Part::Hands) => pair!("light", "validator-hands"),
        (true, Role::Validator, Part::Failed) => pair!("light", "validator-failed"),
        (true, Role::Validator, Part::Full) => pair!("light", "validator-full"),
        (true, Role::Reviewer, Part::Rest) => pair!("light", "reviewer-rest"),
        (true, Role::Reviewer, Part::Busy) => pair!("light", "reviewer-busy"),
        (true, Role::Reviewer, Part::NeedsYou) => pair!("light", "reviewer-needs_you"),
        (true, Role::Reviewer, Part::Hands) => pair!("light", "reviewer-hands"),
        (true, Role::Reviewer, Part::Failed) => pair!("light", "reviewer-failed"),
        (true, Role::Reviewer, Part::Full) => pair!("light", "reviewer-full"),
        (true, Role::Explorer, Part::Rest) => pair!("light", "explorer-rest"),
        (true, Role::Explorer, Part::Busy) => pair!("light", "explorer-busy"),
        (true, Role::Explorer, Part::NeedsYou) => pair!("light", "explorer-needs_you"),
        (true, Role::Explorer, Part::Hands) => pair!("light", "explorer-hands"),
        (true, Role::Explorer, Part::Failed) => pair!("light", "explorer-failed"),
        (true, Role::Explorer, Part::Full) => pair!("light", "explorer-full"),
    }
}
