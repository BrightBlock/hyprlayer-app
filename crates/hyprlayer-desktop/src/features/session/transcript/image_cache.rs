use std::collections::{BTreeMap, HashMap};
use std::io::Cursor;
use std::sync::Arc;

use gpui::{App, EntityId, Global, RenderImage, WeakEntity};
use image::metadata::Orientation;
use image::{DynamicImage, Frame, ImageDecoder, ImageReader, Limits};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::Transcript;

pub(super) const BUDGET_BYTES: usize = 128 << 20;
pub(super) const THUMB_H: f32 = 96.;
pub(super) const PREVIEW_MAX_W: f32 = 560.;
pub(super) const PREVIEW_MAX_H: f32 = 320.;
const FULL_MAX_EDGE: u32 = 4096;
const FULL_MAX_PIXELS: u64 = 16_000_000;
const SOURCE_MAX_BYTES: u64 = 192 << 20;
const DECODE_MEMORY_MB: u32 = 192;
const MB: u64 = 1 << 20;

static DECODES: Semaphore = Semaphore::const_new(2);
static DECODE_MEMORY: Semaphore = Semaphore::const_new(DECODE_MEMORY_MB as usize);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Tier {
    Thumb,
    Preview,
    Full,
}

impl Tier {
    fn key(self) -> &'static str {
        match self {
            Self::Thumb => "thumb",
            Self::Preview => "preview",
            Self::Full => "full",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(super) struct Key {
    pub session: Arc<str>,
    pub path: Arc<str>,
    pub tier: Tier,
    pub scale: u32,
}

impl Key {
    pub(super) fn scale_factor(&self) -> f32 {
        self.scale as f32 / 100.
    }
}

pub(super) fn scale_key(scale: f32) -> u32 {
    (scale * 100.).round().max(100.) as u32
}

struct Entry {
    image: Arc<RenderImage>,
    bytes: usize,
    used: u64,
    owners: HashMap<EntityId, WeakEntity<Transcript>>,
}

#[derive(Default)]
pub(super) struct ImageCache {
    entries: HashMap<Key, Entry>,
    order: BTreeMap<u64, Key>,
    bytes: usize,
    tick: u64,
    peak: usize,
    evicted: u64,
}

impl Global for ImageCache {}

fn image_bytes(image: &RenderImage) -> usize {
    image.as_bytes(0).map_or(0, <[u8]>::len)
}

impl ImageCache {
    fn touch(&mut self, key: &Key) {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self.entries.get_mut(key) {
            self.order.remove(&entry.used);
            entry.used = tick;
            self.order.insert(tick, key.clone());
        }
    }

    pub(super) fn get(
        cx: &mut App,
        key: &Key,
        owner: &WeakEntity<Transcript>,
    ) -> Option<Arc<RenderImage>> {
        let cache = cx.default_global::<Self>();
        cache.touch(key);
        cache.entries.get_mut(key).map(|entry| {
            entry.owners.insert(owner.entity_id(), owner.clone());
            entry.image.clone()
        })
    }

    pub(super) fn contains(cx: &mut App, key: &Key) -> bool {
        cx.default_global::<Self>().entries.contains_key(key)
    }

    pub(super) fn insert(
        cx: &mut App,
        key: Key,
        image: Arc<RenderImage>,
        owner: WeakEntity<Transcript>,
    ) {
        Self::remove(cx, &key);
        let bytes = image_bytes(&image);
        let over: Vec<Key> = {
            let cache = cx.default_global::<Self>();
            let mut total = cache.bytes + bytes;
            cache
                .order
                .values()
                .take_while(|old| {
                    let fits = total <= BUDGET_BYTES;
                    if !fits {
                        total -= cache.entries.get(*old).map_or(0, |e| e.bytes);
                    }
                    !fits
                })
                .cloned()
                .collect()
        };
        over.iter().for_each(|old| Self::remove(cx, old));
        let cache = cx.default_global::<Self>();
        cache.evicted += over.len() as u64;
        cache.tick += 1;
        let tick = cache.tick;
        cache.order.insert(tick, key.clone());
        cache.bytes += bytes;
        cache.entries.insert(
            key,
            Entry {
                image,
                bytes,
                used: tick,
                owners: HashMap::from([(owner.entity_id(), owner)]),
            },
        );
        cache.peak = cache.peak.max(cache.bytes);
    }

    pub(super) fn remove(cx: &mut App, key: &Key) {
        let cache = cx.default_global::<Self>();
        let Some(entry) = cache.entries.remove(key) else {
            return;
        };
        cache.order.remove(&entry.used);
        cache.bytes -= entry.bytes;
        let owners: Vec<WeakEntity<Transcript>> = entry.owners.into_values().collect();
        cx.drop_image(entry.image, None);
        cx.defer(move |cx| {
            owners.iter().for_each(|owner| {
                let _ = owner.update(cx, |_, cx| cx.notify());
            })
        });
    }

    pub(super) fn remove_where(cx: &mut App, keep: impl Fn(&Key) -> bool) {
        let gone: Vec<Key> = cx
            .default_global::<Self>()
            .entries
            .keys()
            .filter(|key| !keep(key))
            .cloned()
            .collect();
        gone.iter().for_each(|key| Self::remove(cx, key));
    }

    pub(super) fn release_owner(cx: &mut App, owner: EntityId) {
        let cache = cx.default_global::<Self>();
        let orphaned: Vec<Key> = cache
            .entries
            .iter_mut()
            .filter_map(|(key, entry)| {
                entry.owners.remove(&owner);
                entry.owners.is_empty().then(|| key.clone())
            })
            .collect();
        orphaned.iter().for_each(|key| Self::remove(cx, key));
    }

    pub(super) fn tiers(cx: &App, session: &str, path: &str) -> Vec<&'static str> {
        let mut tiers: Vec<&'static str> = cx
            .try_global::<Self>()
            .into_iter()
            .flat_map(|cache| cache.entries.keys())
            .filter(|key| &*key.session == session && &*key.path == path)
            .map(|key| key.tier.key())
            .collect();
        tiers.sort_unstable();
        tiers
    }

    pub(super) fn dump(cx: &App) -> Value {
        let Some(cache) = cx.try_global::<Self>() else {
            return json!({ "bytes": 0, "budget": BUDGET_BYTES, "entries": 0 });
        };
        json!({
            "bytes": cache.bytes,
            "budget": BUDGET_BYTES,
            "peak": cache.peak,
            "entries": cache.entries.len(),
            "evicted": cache.evicted,
            "multiFrame": cache.entries.values().filter(|e| e.image.as_bytes(1).is_some()).count(),
        })
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum DecodeError {
    TooLarge,
    Undecodable,
}

pub(super) struct Decoded {
    pub image: Arc<RenderImage>,
    pub width: u32,
    pub height: u32,
}

struct Header {
    width: u32,
    height: u32,
    source_bytes: u64,
}

fn oriented(width: u32, height: u32, orientation: Orientation) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    }
}

fn reader(bytes: &[u8]) -> Result<ImageReader<Cursor<&[u8]>>, DecodeError> {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| DecodeError::Undecodable)
}

fn header(bytes: &[u8]) -> Result<Header, DecodeError> {
    let mut decoder = reader(bytes)?
        .into_decoder()
        .map_err(|_| DecodeError::Undecodable)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let (w, h) = decoder.dimensions();
    let (width, height) = oriented(w, h, orientation);
    let source_bytes = decoder.total_bytes();
    match source_bytes > SOURCE_MAX_BYTES || width == 0 || height == 0 {
        true => Err(DecodeError::TooLarge),
        false => Ok(Header {
            width,
            height,
            source_bytes,
        }),
    }
}

pub(super) fn target(tier: Tier, width: u32, height: u32, scale: f32) -> (u32, u32) {
    let (w, h) = (width.max(1) as f64, height.max(1) as f64);
    let fit = match tier {
        Tier::Thumb => {
            let tall = f64::from(THUMB_H * scale) / h;
            tall.min(f64::from(PREVIEW_MAX_W * scale) / w)
        }
        Tier::Preview => {
            (f64::from(PREVIEW_MAX_W * scale) / w).min(f64::from(PREVIEW_MAX_H * scale) / h)
        }
        Tier::Full => {
            (f64::from(FULL_MAX_EDGE) / w.max(h)).min((FULL_MAX_PIXELS as f64 / (w * h)).sqrt())
        }
    }
    .min(1.);
    (
        ((w * fit).round() as u32).max(1),
        ((h * fit).round() as u32).max(1),
    )
}

fn decode_now(bytes: &[u8], tier: Tier, scale: f32, head: &Header) -> Result<Decoded, DecodeError> {
    let mut limits = Limits::default();
    limits.max_alloc = Some(head.source_bytes + 16 * MB);
    let mut source = reader(bytes)?;
    source.limits(limits);
    let mut decoder = source
        .into_decoder()
        .map_err(|_| DecodeError::Undecodable)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| DecodeError::Undecodable)?;
    image.apply_orientation(orientation);
    let (tw, th) = target(tier, image.width(), image.height(), scale);
    let sized = match (tw, th) == (image.width(), image.height()) {
        true => image,
        false => image.thumbnail_exact(tw, th),
    };
    let mut pixels = sized.into_rgba8();
    pixels.pixels_mut().for_each(|pixel| pixel.0.swap(0, 2));
    Ok(Decoded {
        image: Arc::new(RenderImage::new(vec![Frame::new(pixels)])),
        width: head.width,
        height: head.height,
    })
}

pub(super) async fn decode(bytes: Vec<u8>, key: &Key) -> Result<Decoded, DecodeError> {
    let head = header(&bytes)?;
    let (tw, th) = target(key.tier, head.width, head.height, key.scale_factor());
    let out_bytes = u64::from(tw) * u64::from(th) * 4;
    let need = (head.source_bytes + out_bytes)
        .div_ceil(MB)
        .min(u64::from(DECODE_MEMORY_MB)) as u32;
    let _running = DECODES
        .acquire()
        .await
        .map_err(|_| DecodeError::Undecodable)?;
    let _memory = DECODE_MEMORY
        .acquire_many(need.max(1))
        .await
        .map_err(|_| DecodeError::Undecodable)?;
    decode_now(&bytes, key.tier, key.scale_factor(), &head)
}
