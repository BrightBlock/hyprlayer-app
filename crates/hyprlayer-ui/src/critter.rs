use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, Corners, Div, Element, ElementId,
    Global, GlobalElementId, Hsla, InspectorElementId, IntoElement, LayoutId, ParentElement as _,
    Pixels, RenderImage, RenderOnce, Rgba, SharedString, Style, Styled as _, Svg,
    TimedTransformation, Transformation, Window, canvas, div, fill, point, px, radians, size, svg,
};
use image::codecs::png::PngEncoder;
use image::imageops::{self, FilterType};
use image::{ColorType, Frame, GrayImage, ImageEncoder as _, ImageFormat, RgbaImage};

use crate::scale::{device_pixels, zpx};
use crate::theme::{self, Critters, Tokens};

pub const SIZE: f32 = 24.0;
pub const SCIFI_SIZE: f32 = 32.0;
pub const RING_SIZE: f32 = 32.0;
pub const FULL_SIZE: f32 = 112.0;
const GRID: f32 = 12.0;
const RING_RADIUS: f32 = 9.5;
const RING_HALF_STROKE: f32 = 1.0;
const DOT_RADIUS: f32 = 3.5;
const RING_GLOW_EDGE: f32 = 15.6;
const RING_ARC_CORE_HALF: f32 = std::f32::consts::FRAC_PI_6;
const RING_ARC_FEATHER: f32 = 35.0 * std::f32::consts::PI / 180.0;

const CYCLE: Duration = Duration::from_secs(9);
const STEPS: usize = 45;
const RING_MAX_FPS: f32 = 60.0;
const BEAM_OPACITY: [f32; 4] = [0.88, 0.62, 0.38, 0.18];
const BEAM_HALF_AT_EYE: f32 = 1.0;
const BEAM_HALF_GROW: f32 = 0.5;
const BEAM_SUBSAMPLES: u32 = 8;
const GLANCE_BEAM_SHIFT_PX: f32 = -1.32;
const BLINK_BEAM_DIM: f32 = 0.25;
const MAX_CACHED: usize = 512;
const MAX_BASE_CACHED: usize = 128;

const BUSY_TILT_HALF: [i8; STEPS] = [
    0, 0, 0, 0, 0, 0, 0, 0, -1, -2, -3, -4, -5, -6, -6, -6, -6, -6, -6, -4, -2, 0, 0, 0, 0, 0, 0,
    2, 4, 6, 6, 6, 6, 6, 6, 6, 5, 4, 3, 2, 1, 0, 0, 0, 0,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Set {
    #[default]
    Classic,
    SciFi,
    Ring,
}

impl Set {
    pub fn id(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::SciFi => "sci-fi",
            Self::Ring => "ring",
        }
    }

    pub fn box_size(self) -> f32 {
        match self {
            Self::Classic => SIZE,
            Self::SciFi => SCIFI_SIZE,
            Self::Ring => RING_SIZE,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
            Self::Implementer => (22.14, 13.81),
            Self::Validator => (23.23, 10.96),
            Self::Reviewer => (21.92, 10.96),
            Self::Explorer => (23.23, 11.18),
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
        Set::Ring => {
            RingCritter::new(RingVariant::Rest, hue, t.is_light(), RING_SIZE).into_any_element()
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
    pub tokens: &'a Tokens,
}

pub fn sidebar(spec: SidebarSpec<'_>, cx: &App) -> AnyElement {
    match spec.set {
        Set::Classic => match spec.pose {
            Pose::Busy => busy(spec.id, spec.role, spec.hue, spec.seed, spec.tokens, cx),
            Pose::Rest | Pose::NeedsYou | Pose::Failed => critter(spec.role, spec.hue, spec.tokens),
        },
        Set::SciFi => scifi_sidebar(spec, cx),
        Set::Ring => ring_sidebar(spec, cx),
    }
}

fn ring_sidebar(spec: SidebarSpec<'_>, cx: &App) -> AnyElement {
    let light = spec.tokens.is_light();
    let still =
        |variant, colour| RingCritter::new(variant, colour, light, RING_SIZE).into_any_element();
    match spec.pose {
        Pose::Rest => still(RingVariant::Rest, spec.hue),
        Pose::Failed => still(RingVariant::Failed, spec.tokens.ink_4),
        Pose::NeedsYou => still(RingVariant::NeedsYou, spec.tokens.bad),
        Pose::Busy if cx.reduce_motion() => still(RingVariant::BusyStatic, spec.hue),
        Pose::Busy => RingBusy::new(spec.hue, spec.seed, light, RING_SIZE).into_any_element(),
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
        Pose::NeedsYou => still(Variant::NeedsYou(rgb_bytes(spec.tokens.bad))),
        Pose::Busy if cx.reduce_motion() => still(Variant::Busy(0, Eyes::Rest)),
        Pose::Busy => {
            let offset = spec.seed / 8;
            // WHY: steps redraw only when the shared clock ticks, so all busy rows share five a second.
            let clock = Animation::new(CYCLE).repeat_synced().with_steps(STEPS);
            div()
                .flex_none()
                .with_animation(ElementId::Name(spec.id), clock, move |el, at| {
                    let step = (at * STEPS as f32).round() as usize;
                    let at_step = (step + offset) % STEPS;
                    let tilt = BUSY_TILT_HALF[at_step];
                    let eyes = match (role, eyes_at(at_step)) {
                        (Role::Implementer, Eyes::Glance) => Eyes::Rest,
                        (_, eyes) => eyes,
                    };
                    el.child(SciFiCritter::new(
                        role,
                        Variant::Busy(tilt, eyes),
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
    Failed,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Variant {
    Rest,
    Failed,
    Busy(i8, Eyes),
    NeedsYou([u8; 3]),
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RingVariant {
    Rest,
    BusyStatic,
    BusyBase,
    NeedsYou,
    Failed,
}

#[derive(Clone)]
struct RingTurningMasks {
    glow: Arc<[u8]>,
    arc: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CacheKind {
    SciFi { role: Role, variant: Variant },
    Ring { variant: RingVariant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    kind: CacheKind,
    hue: [u8; 3],
    light: bool,
    device_px: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct BaseKey {
    role: Role,
    part: Part,
    eyes: Eyes,
    hue: [u8; 3],
    light: bool,
    device_px: u32,
}

struct BusyEyes {
    open: GrayImage,
    closed: GrayImage,
    glance: Option<GrayImage>,
}

impl BusyEyes {
    fn for_eyes(&self, eyes: Eyes) -> &GrayImage {
        match eyes {
            Eyes::Rest => &self.open,
            Eyes::Blink => &self.closed,
            Eyes::Glance => self.glance.as_ref().unwrap_or(&self.open),
        }
    }
}

struct DecodedPart {
    armour: RgbaImage,
    light: GrayImage,
    face: Option<GrayImage>,
    busy_eyes: Option<BusyEyes>,
}

#[derive(Default)]
struct CritterCache {
    active_set: Set,
    theme_gen: u64,
    scale_bits: u32,
    rem_bits: u32,
    images: HashMap<CacheKey, Arc<RenderImage>>,
    order: VecDeque<CacheKey>,
    bases: HashMap<BaseKey, RgbaImage>,
    base_order: VecDeque<BaseKey>,
    ring_masks: HashMap<(bool, u32), RingTurningMasks>,
    sources_light: Option<bool>,
    sources: HashMap<(Role, Part), DecodedPart>,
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
        if self.images.is_empty() && self.bases.is_empty() && self.ring_masks.is_empty() {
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
        self.ring_masks.clear();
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

    fn source(&mut self, light: bool, role: Role, part: Part) -> &DecodedPart {
        if self.sources_light != Some(light) {
            self.sources.clear();
            self.sources_light = Some(light);
        }
        self.sources.entry((role, part)).or_insert_with(|| {
            let decode_luma = |bytes: &'static [u8]| {
                image::load_from_memory_with_format(bytes, ImageFormat::Png)
                    .expect("embedded critter light PNG")
                    .into_luma8()
            };
            let embedded = embedded_part(light, role, part);
            let armour = image::load_from_memory_with_format(embedded.armour, ImageFormat::Png)
                .expect("embedded critter armour PNG")
                .into_rgba8();
            let light = decode_luma(embedded.light);
            let face = embedded.face.map(decode_luma);
            let busy_eyes = embedded.busy_eyes.map(|eyes| BusyEyes {
                open: decode_luma(eyes.open),
                closed: decode_luma(eyes.closed),
                glance: eyes.glance.map(decode_luma),
            });
            DecodedPart {
                armour,
                light,
                face,
                busy_eyes,
            }
        })
    }

    fn resized_base(&mut self, key: BaseKey, tint: [u8; 3]) -> RgbaImage {
        if let Some(found) = self.bases.get(&key) {
            return found.clone();
        }
        let lit = {
            let part = self.source(key.light, key.role, key.part);
            let mut out = apply_light(&part.armour, &part.light, tint);
            if let Some(eyes) = &part.busy_eyes {
                add_light(&mut out, eyes.for_eyes(key.eyes), tint);
            }
            out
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
        let rgba = match key.kind {
            CacheKind::SciFi { role, variant } => {
                let tint = tint_rgb(key.hue, key.light);
                match variant {
                    Variant::Rest => {
                        let lit = {
                            let part = self.source(key.light, role, Part::Rest);
                            let mut out = apply_light(&part.armour, &part.light, tint);
                            if let Some(face) = &part.face {
                                add_light(&mut out, face, tint);
                            }
                            out
                        };
                        fit_premultiplied(lit, key.device_px)
                    }
                    Variant::NeedsYou(alert) => {
                        let face_tint = tint_rgb(alert, key.light);
                        let lit = {
                            let part = self.source(key.light, role, Part::Rest);
                            let mut out = apply_light(&part.armour, &part.light, tint);
                            if let Some(face) = &part.face {
                                add_light(&mut out, face, face_tint);
                            }
                            out
                        };
                        fit_premultiplied(lit, key.device_px)
                    }
                    Variant::Failed => {
                        let lit = {
                            let part = self.source(key.light, role, Part::Failed);
                            apply_light(&part.armour, &part.light, tint)
                        };
                        fit_premultiplied(lit, key.device_px)
                    }
                    Variant::Full => {
                        let lit = {
                            let part = self.source(key.light, role, Part::Full);
                            apply_light(&part.armour, &part.light, tint)
                        };
                        fit_premultiplied(lit, key.device_px)
                    }
                    Variant::Busy(tilt_half, eyes) => {
                        let base_key = BaseKey {
                            role,
                            part: Part::Busy,
                            eyes,
                            hue: key.hue,
                            light: key.light,
                            device_px: key.device_px,
                        };
                        let mut out = self.resized_base(base_key, tint);
                        composite_beam(&mut out, role, tint, f32::from(tilt_half) * 0.5, eyes);
                        out
                    }
                }
            }
            CacheKind::Ring { variant } => render_ring(variant, key.hue, key.light, key.device_px),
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

    fn ring_turning_masks(&mut self, light: bool, device_px: u32) -> RingTurningMasks {
        self.ring_masks
            .entry((light, device_px))
            .or_insert_with(|| render_ring_turning_masks(light, device_px))
            .clone()
    }
}

pub fn sync_cache(active_set: Set, window: &mut Window, cx: &mut App) {
    if !cx.has_global::<CritterCache>() {
        return;
    }
    let theme_gen = theme::generation(cx);
    let scale_bits = window.scale_factor().to_bits();
    let rem_bits = f32::from(window.rem_size()).to_bits();
    let cache = cx.global_mut::<CritterCache>();
    if active_set == Set::Classic {
        cache.clear_images(window);
        cache.sources.clear();
        cache.sources_light = None;
        cache.active_set = active_set;
        return;
    }
    if cache.active_set != active_set {
        cache.clear_images(window);
        if active_set != Set::SciFi {
            cache.sources.clear();
            cache.sources_light = None;
        }
        cache.active_set = active_set;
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

fn rgb_bytes(color: Hsla) -> [u8; 3] {
    let rgb = color.to_rgb();
    let byte = |v: f32| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    [byte(rgb.r), byte(rgb.g), byte(rgb.b)]
}

impl SciFiCritter {
    fn new(role: Role, variant: Variant, hue: Hsla, light: bool, box_px: f32) -> Self {
        Self {
            role,
            variant,
            hue: rgb_bytes(hue),
            light,
            box_px,
        }
    }
}

impl RenderOnce for SciFiCritter {
    fn render(self, window: &mut Window, cx: &mut App) -> impl gpui::IntoElement {
        let device = device_pixels(zpx(self.box_px).to_pixels(window.rem_size()), window) as u32;
        let key = CacheKey {
            kind: CacheKind::SciFi {
                role: self.role,
                variant: self.variant,
            },
            hue: self.hue,
            light: self.light,
            device_px: device,
        };
        paint_cached_image(key, window, cx)
    }
}

#[derive(IntoElement)]
struct RingCritter {
    variant: RingVariant,
    hue: [u8; 3],
    light: bool,
    box_px: f32,
}

impl RingCritter {
    fn new(variant: RingVariant, hue: Hsla, light: bool, box_px: f32) -> Self {
        Self {
            variant,
            hue: rgb_bytes(hue),
            light,
            box_px,
        }
    }
}

impl RenderOnce for RingCritter {
    fn render(self, window: &mut Window, cx: &mut App) -> impl gpui::IntoElement {
        let device = device_pixels(zpx(self.box_px).to_pixels(window.rem_size()), window) as u32;
        let key = CacheKey {
            kind: CacheKind::Ring {
                variant: self.variant,
            },
            hue: self.hue,
            light: self.light,
            device_px: device,
        };
        paint_cached_image(key, window, cx)
    }
}

#[derive(IntoElement)]
struct RingBusy {
    hue: [u8; 3],
    seed: usize,
    light: bool,
    box_px: f32,
}

impl RingBusy {
    fn new(hue: Hsla, seed: usize, light: bool, box_px: f32) -> Self {
        Self {
            hue: rgb_bytes(hue),
            seed,
            light,
            box_px,
        }
    }
}

impl RenderOnce for RingBusy {
    fn render(self, window: &mut Window, cx: &mut App) -> impl gpui::IntoElement {
        let scale = window.scale_factor();
        let rem = window.rem_size();
        let theme_gen = theme::generation(cx);
        let device_px = device_pixels(zpx(self.box_px).to_pixels(rem), window) as u32;
        let base_key = CacheKey {
            kind: CacheKind::Ring {
                variant: RingVariant::BusyBase,
            },
            hue: self.hue,
            light: self.light,
            device_px,
        };
        let (base, masks) = {
            let cache = cx.default_global::<CritterCache>();
            let base = cache.get_or_build(
                base_key,
                theme_gen,
                scale.to_bits(),
                f32::from(rem).to_bits(),
                window,
            );
            let masks = cache.ring_turning_masks(self.light, device_px);
            (base, masks)
        };
        let rgb = ring_tint(self.hue, self.light);
        let tint: Hsla = Rgba {
            r: f32::from(rgb[0]) / 255.0,
            g: f32::from(rgb[1]) / 255.0,
            b: f32::from(rgb[2]) / 255.0,
            a: 1.0,
        }
        .into();
        let (_, arc_glow_k, _, _) = ring_busy_params(self.light);
        let offset = (self.seed % STEPS) as f32 * std::f32::consts::TAU / STEPS as f32;
        let spin = TimedTransformation::rotation(CYCLE, Transformation::rotate(radians(offset)))
            .with_max_fps(RING_MAX_FPS);
        let side = px(device_px as f32 / scale);
        let glow = svg()
            .data(&masks.glow)
            .size(side)
            .text_color(tint.opacity(arc_glow_k))
            .with_timed_transformation(spin);
        let arc = svg()
            .data(&masks.arc)
            .size(side)
            .text_color(tint)
            .with_timed_transformation(spin);
        BusyRingElement {
            base,
            glow,
            arc,
            device_px,
            scale,
        }
    }
}

struct BusyRingElement {
    base: Arc<RenderImage>,
    glow: Svg,
    arc: Svg,
    device_px: u32,
    scale: f32,
}

impl BusyRingElement {
    fn snapped(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        // WHY: snap bounds before paint_image and Svg::paint so the turning center aligns with the still ring.
        let snapped = point(
            px((f32::from(bounds.origin.x) * self.scale).round() / self.scale),
            px((f32::from(bounds.origin.y) * self.scale).round() / self.scale),
        );
        let side = px(self.device_px as f32 / self.scale);
        Bounds::new(snapped, size(side, side))
    }
}

impl Element for BusyRingElement {
    type RequestLayoutState = (
        <Svg as Element>::RequestLayoutState,
        <Svg as Element>::RequestLayoutState,
    );
    type PrepaintState = (
        <Svg as Element>::PrepaintState,
        <Svg as Element>::PrepaintState,
    );

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let side = px(self.device_px as f32 / self.scale);
        let style = Style {
            flex_shrink: 0.0,
            size: size(side.into(), side.into()),
            ..Style::default()
        };
        let layout_id = window.request_layout(style, None, cx);
        let (_, glow_state) = self.glow.request_layout(id, inspector_id, window, cx);
        let (_, arc_state) = self.arc.request_layout(id, inspector_id, window, cx);
        (layout_id, (glow_state, arc_state))
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let rect = self.snapped(bounds);
        let glow = self
            .glow
            .prepaint(id, inspector_id, rect, &mut request_layout.0, window, cx);
        let arc = self
            .arc
            .prepaint(id, inspector_id, rect, &mut request_layout.1, window, cx);
        (glow, arc)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let rect = self.snapped(bounds);
        let _ = window.paint_image(rect, rect, Corners::default(), self.base.clone(), 0, false);
        self.glow.paint(
            id,
            inspector_id,
            rect,
            &mut request_layout.0,
            &mut prepaint.0,
            window,
            cx,
        );
        self.arc.paint(
            id,
            inspector_id,
            rect,
            &mut request_layout.1,
            &mut prepaint.1,
            window,
            cx,
        );
    }
}

fn paint_cached_image(key: CacheKey, window: &mut Window, cx: &mut App) -> Div {
    let scale = window.scale_factor();
    let rem = window.rem_size();
    let theme_gen = theme::generation(cx);
    let image = cx.default_global::<CritterCache>().get_or_build(
        key,
        theme_gen,
        scale.to_bits(),
        f32::from(rem).to_bits(),
        window,
    );
    let side = px(key.device_px as f32 / scale);
    let paint = move |bounds: Bounds<Pixels>, _: (), window: &mut Window, _: &mut App| {
        // WHY: snap to whole device pixels so 1:1 device-sized cached images never bilinear-blur.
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

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ring_tint(hue: [u8; 3], light_mode: bool) -> [u8; 3] {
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
        false => ((s * 1.45).min(0.82).max(s), (max * 1.05).min(1.0)),
        true => ((s * 1.35).min(0.90).max(s), max * 0.95),
    };
    let (r2, g2, b2) = hsv_to_rgb(h, s2, v2);
    [
        (r2 * 255.0).round().clamp(0.0, 255.0) as u8,
        (g2 * 255.0).round().clamp(0.0, 255.0) as u8,
        (b2 * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn ring_busy_params(light: bool) -> (f32, f32, f32, f32) {
    if light {
        (0.25, 0.14, 0.06, 1.8)
    } else {
        (0.28, 0.22, 0.14, 2.0)
    }
}

fn ring_arc_weight(dx: f32, dy: f32, arc_center: f32) -> f32 {
    let theta = dy.atan2(dx);
    let mut da = (theta - arc_center).rem_euclid(std::f32::consts::TAU);
    if da > std::f32::consts::PI {
        da = std::f32::consts::TAU - da;
    }
    1.0 - smoothstep(
        RING_ARC_CORE_HALF,
        RING_ARC_CORE_HALF + RING_ARC_FEATHER,
        da,
    )
}

fn render_ring(variant: RingVariant, hue: [u8; 3], light: bool, side: u32) -> RgbaImage {
    let side = side.max(1);
    let mut out = RgbaImage::new(side, side);
    let rgb = match variant {
        RingVariant::Failed => hue,
        RingVariant::Rest
        | RingVariant::BusyStatic
        | RingVariant::BusyBase
        | RingVariant::NeedsYou => ring_tint(hue, light),
    };
    let half = side as f32 * 0.5;
    let unit = side as f32 / RING_SIZE;
    let inv_unit = RING_SIZE / side as f32;
    let arc_center = -std::f32::consts::FRAC_PI_4;
    for py in 0..side {
        let dy = (py as f32 + 0.5 - half) * inv_unit;
        for px_x in 0..side {
            let dx = (px_x as f32 + 0.5 - half) * inv_unit;
            let r = dx.hypot(dy);
            if r >= RING_GLOW_EDGE {
                continue;
            }
            let edge_fade = 1.0 - smoothstep(RING_GLOW_EDGE - 1.6, RING_GLOW_EDGE, r);
            let sd_ring = ((r - RING_RADIUS).abs() - RING_HALF_STROKE) * unit;
            let cov_ring = smoothstep(0.6, -0.6, sd_ring);
            let sd_dot = (r - DOT_RADIUS) * unit;
            let cov_dot = smoothstep(0.6, -0.6, sd_dot);
            let g_ring = ((r - RING_RADIUS).abs() - RING_HALF_STROKE).max(0.0);
            let g_dot = (r - DOT_RADIUS).max(0.0);
            let alpha = match variant {
                RingVariant::Failed => {
                    let strength = if light { 0.68 } else { 0.62 };
                    cov_ring * strength
                }
                RingVariant::Rest => {
                    let (glow_k, sigma) = if light { (0.07, 1.7) } else { (0.11, 2.0) };
                    let inv2 = 1.0 / (2.0 * sigma * sigma);
                    let glow = glow_k
                        * ((-g_ring * g_ring * inv2).exp() + (-g_dot * g_dot * inv2).exp())
                            .min(1.0)
                        * edge_fade;
                    cov_ring.max(cov_dot).max(glow)
                }
                RingVariant::NeedsYou => {
                    let (glow_k, sigma) = if light { (0.26, 2.1) } else { (0.30, 2.2) };
                    let inv2 = 1.0 / (2.0 * sigma * sigma);
                    let glow = glow_k
                        * ((-g_ring * g_ring * inv2).exp() + (-g_dot * g_dot * inv2).exp())
                            .min(1.15)
                        * edge_fade;
                    cov_ring.max(cov_dot).max(glow.min(0.45))
                }
                RingVariant::BusyBase => {
                    let (dim_ring, _, dot_glow_k, sigma) = ring_busy_params(light);
                    let inv2 = 1.0 / (2.0 * sigma * sigma);
                    let dot_glow = dot_glow_k * (-g_dot * g_dot * inv2).exp() * edge_fade;
                    (cov_ring * dim_ring).max(cov_dot).max(dot_glow)
                }
                RingVariant::BusyStatic => {
                    let (dim_ring, arc_glow_k, dot_glow_k, sigma) = ring_busy_params(light);
                    let arc = ring_arc_weight(dx, dy, arc_center);
                    let ring_a = cov_ring * (dim_ring + (1.0 - dim_ring) * arc);
                    let inv2 = 1.0 / (2.0 * sigma * sigma);
                    let arc_glow = arc_glow_k * arc * (-g_ring * g_ring * inv2).exp() * edge_fade;
                    let dot_glow = dot_glow_k * (-g_dot * g_dot * inv2).exp() * edge_fade;
                    let glow = (arc_glow + dot_glow).min(0.35);
                    ring_a.max(cov_dot).max(glow)
                }
            };
            let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
            if a > 0 {
                out.put_pixel(px_x, py, image::Rgba([rgb[0], rgb[1], rgb[2], a]));
            }
        }
    }
    out
}

fn render_ring_turning_masks(light: bool, device_px: u32) -> RingTurningMasks {
    let device_px = device_px.max(1);
    // WHY: gpui rasterizes SVGs at 2x device pixels (`SMOOTH_SVG_SCALE_FACTOR`), so match that size 1:1.
    let mask_side = device_px * 2;
    let mut glow_img = RgbaImage::new(mask_side, mask_side);
    let mut arc_img = RgbaImage::new(mask_side, mask_side);
    let (dim_ring, arc_glow_k, dot_glow_k, sigma) = ring_busy_params(light);
    let inv2 = 1.0 / (2.0 * sigma * sigma);
    let half = mask_side as f32 * 0.5;
    let unit_dev = device_px as f32 / RING_SIZE;
    let inv_unit_mask = RING_SIZE / mask_side as f32;
    let arc_center = -std::f32::consts::FRAC_PI_4;
    for py in 0..mask_side {
        let dy = (py as f32 + 0.5 - half) * inv_unit_mask;
        for px_x in 0..mask_side {
            let dx = (px_x as f32 + 0.5 - half) * inv_unit_mask;
            let r = dx.hypot(dy);
            if r >= RING_GLOW_EDGE {
                continue;
            }
            let edge_fade = 1.0 - smoothstep(RING_GLOW_EDGE - 1.6, RING_GLOW_EDGE, r);
            let sd_ring = ((r - RING_RADIUS).abs() - RING_HALF_STROKE) * unit_dev;
            let cov_ring = smoothstep(0.6, -0.6, sd_ring);
            let sd_dot = (r - DOT_RADIUS) * unit_dev;
            let cov_dot = smoothstep(0.6, -0.6, sd_dot);
            let g_ring = ((r - RING_RADIUS).abs() - RING_HALF_STROKE).max(0.0);
            let g_dot = (r - DOT_RADIUS).max(0.0);
            let dot_glow = dot_glow_k * (-g_dot * g_dot * inv2).exp() * edge_fade;
            let a_still = (cov_ring * dim_ring).max(cov_dot).max(dot_glow);
            if a_still >= 1.0 {
                continue;
            }
            let arc = ring_arc_weight(dx, dy, arc_center);
            if arc <= 0.0 {
                continue;
            }
            let ring_a = cov_ring * (dim_ring + (1.0 - dim_ring) * arc);
            let arc_glow = arc_glow_k * arc * (-g_ring * g_ring * inv2).exp() * edge_fade;
            let glow_total = (arc_glow + dot_glow).min(0.35);
            let target = ring_a.max(cov_dot).max(glow_total);
            if target <= a_still {
                continue;
            }
            // WHY: split glow and arc so Linux/Windows monochrome text-contrast shaders never boost the soft glow.
            let glow_want = glow_total.max(a_still).min(target);
            let glow_alpha = ((glow_want - a_still) / (1.0 - a_still)).clamp(0.0, arc_glow_k);
            let glow_mask = (glow_alpha / arc_glow_k).clamp(0.0, 1.0);
            let after_glow = a_still + (1.0 - a_still) * glow_alpha;
            let arc_mask = if after_glow >= 1.0 {
                0.0
            } else {
                ((target - after_glow) / (1.0 - after_glow)).clamp(0.0, 1.0)
            };
            let ga = (glow_mask * 255.0).round() as u8;
            if ga > 0 {
                glow_img.put_pixel(px_x, py, image::Rgba([255, 255, 255, ga]));
            }
            let aa = (arc_mask * 255.0).round() as u8;
            if aa > 0 {
                arc_img.put_pixel(px_x, py, image::Rgba([255, 255, 255, aa]));
            }
        }
    }
    RingTurningMasks {
        glow: encode_alpha_mask_svg(&glow_img),
        arc: encode_alpha_mask_svg(&arc_img),
    }
}

fn encode_alpha_mask_svg(mask: &RgbaImage) -> Arc<[u8]> {
    let (w, h) = mask.dimensions();
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(mask.as_raw(), w, h, ColorType::Rgba8.into())
        .expect("encode ring mask PNG");
    let encoded = encode_base64(&png);
    let markup = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}"><image width="{w}" height="{h}" href="data:image/png;base64,{encoded}"/></svg>"#
    );
    Arc::from(markup.into_bytes())
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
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
    add_light(&mut out, light, tint);
    out
}

fn add_light(out: &mut RgbaImage, light: &GrayImage, tint: [u8; 3]) {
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

fn composite_beam(dst: &mut RgbaImage, role: Role, colour: [u8; 3], tilt: f32, eyes: Eyes) {
    let side = dst.width();
    let (base_x0, y0) = role.beam_from();
    let x0 = match (role, eyes) {
        (Role::Implementer, _) | (_, Eyes::Rest | Eyes::Blink) => base_x0,
        (_, Eyes::Glance) => base_x0 + GLANCE_BEAM_SHIFT_PX,
    };
    let dim = if eyes == Eyes::Blink {
        BLINK_BEAM_DIM
    } else {
        1.0
    };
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
                        sum_alpha += BEAM_OPACITY[band] * dim;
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

struct BusyEyeBytes {
    open: &'static [u8],
    closed: &'static [u8],
    glance: Option<&'static [u8]>,
}

struct EmbeddedPart {
    armour: &'static [u8],
    light: &'static [u8],
    face: Option<&'static [u8]>,
    busy_eyes: Option<BusyEyeBytes>,
}

macro_rules! pair {
    ($mode:literal, $name:literal) => {
        EmbeddedPart {
            armour: include_bytes!(concat!("../assets/critters/", $mode, "/", $name, ".png")),
            light: include_bytes!(concat!(
                "../assets/critters/",
                $mode,
                "/",
                $name,
                ".light.png"
            )),
            face: None,
            busy_eyes: None,
        }
    };
}

macro_rules! rest_triple {
    ($mode:literal, $role:literal) => {
        EmbeddedPart {
            armour: include_bytes!(concat!(
                "../assets/critters/",
                $mode,
                "/",
                $role,
                "-rest.png"
            )),
            light: include_bytes!(concat!(
                "../assets/critters/",
                $mode,
                "/",
                $role,
                "-rest.light.png"
            )),
            face: Some(include_bytes!(concat!(
                "../assets/critters/",
                $mode,
                "/",
                $role,
                "-face.light.png"
            ))),
            busy_eyes: None,
        }
    };
}

macro_rules! busy_with_glance {
    ($mode:literal, $role:literal) => {
        EmbeddedPart {
            armour: include_bytes!(concat!(
                "../assets/critters/",
                $mode,
                "/",
                $role,
                "-busy.png"
            )),
            light: include_bytes!(concat!(
                "../assets/critters/",
                $mode,
                "/",
                $role,
                "-busy.light.png"
            )),
            face: None,
            busy_eyes: Some(BusyEyeBytes {
                open: include_bytes!(concat!(
                    "../assets/critters/",
                    $mode,
                    "/",
                    $role,
                    "-busy-eyes.light.png"
                )),
                closed: include_bytes!(concat!(
                    "../assets/critters/",
                    $mode,
                    "/",
                    $role,
                    "-busy-closed.light.png"
                )),
                glance: Some(include_bytes!(concat!(
                    "../assets/critters/",
                    $mode,
                    "/",
                    $role,
                    "-busy-glance.light.png"
                ))),
            }),
        }
    };
}

macro_rules! busy_no_glance {
    ($mode:literal, $role:literal) => {
        EmbeddedPart {
            armour: include_bytes!(concat!(
                "../assets/critters/",
                $mode,
                "/",
                $role,
                "-busy.png"
            )),
            light: include_bytes!(concat!(
                "../assets/critters/",
                $mode,
                "/",
                $role,
                "-busy.light.png"
            )),
            face: None,
            busy_eyes: Some(BusyEyeBytes {
                open: include_bytes!(concat!(
                    "../assets/critters/",
                    $mode,
                    "/",
                    $role,
                    "-busy-eyes.light.png"
                )),
                closed: include_bytes!(concat!(
                    "../assets/critters/",
                    $mode,
                    "/",
                    $role,
                    "-busy-closed.light.png"
                )),
                glance: None,
            }),
        }
    };
}

fn embedded_part(light: bool, role: Role, part: Part) -> EmbeddedPart {
    match (light, role, part) {
        (false, Role::Implementer, Part::Rest) => rest_triple!("dark", "implementer"),
        (false, Role::Implementer, Part::Busy) => busy_no_glance!("dark", "implementer"),
        (false, Role::Implementer, Part::Failed) => pair!("dark", "implementer-failed"),
        (false, Role::Implementer, Part::Full) => pair!("dark", "implementer-full"),
        (false, Role::Validator, Part::Rest) => rest_triple!("dark", "validator"),
        (false, Role::Validator, Part::Busy) => busy_with_glance!("dark", "validator"),
        (false, Role::Validator, Part::Failed) => pair!("dark", "validator-failed"),
        (false, Role::Validator, Part::Full) => pair!("dark", "validator-full"),
        (false, Role::Reviewer, Part::Rest) => rest_triple!("dark", "reviewer"),
        (false, Role::Reviewer, Part::Busy) => busy_with_glance!("dark", "reviewer"),
        (false, Role::Reviewer, Part::Failed) => pair!("dark", "reviewer-failed"),
        (false, Role::Reviewer, Part::Full) => pair!("dark", "reviewer-full"),
        (false, Role::Explorer, Part::Rest) => rest_triple!("dark", "explorer"),
        (false, Role::Explorer, Part::Busy) => busy_with_glance!("dark", "explorer"),
        (false, Role::Explorer, Part::Failed) => pair!("dark", "explorer-failed"),
        (false, Role::Explorer, Part::Full) => pair!("dark", "explorer-full"),
        (true, Role::Implementer, Part::Rest) => rest_triple!("light", "implementer"),
        (true, Role::Implementer, Part::Busy) => busy_no_glance!("light", "implementer"),
        (true, Role::Implementer, Part::Failed) => pair!("light", "implementer-failed"),
        (true, Role::Implementer, Part::Full) => pair!("light", "implementer-full"),
        (true, Role::Validator, Part::Rest) => rest_triple!("light", "validator"),
        (true, Role::Validator, Part::Busy) => busy_with_glance!("light", "validator"),
        (true, Role::Validator, Part::Failed) => pair!("light", "validator-failed"),
        (true, Role::Validator, Part::Full) => pair!("light", "validator-full"),
        (true, Role::Reviewer, Part::Rest) => rest_triple!("light", "reviewer"),
        (true, Role::Reviewer, Part::Busy) => busy_with_glance!("light", "reviewer"),
        (true, Role::Reviewer, Part::Failed) => pair!("light", "reviewer-failed"),
        (true, Role::Reviewer, Part::Full) => pair!("light", "reviewer-full"),
        (true, Role::Explorer, Part::Rest) => rest_triple!("light", "explorer"),
        (true, Role::Explorer, Part::Busy) => busy_with_glance!("light", "explorer"),
        (true, Role::Explorer, Part::Failed) => pair!("light", "explorer-failed"),
        (true, Role::Explorer, Part::Full) => pair!("light", "explorer-full"),
    }
}
