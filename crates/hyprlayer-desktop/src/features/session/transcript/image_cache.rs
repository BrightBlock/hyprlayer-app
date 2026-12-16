use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use gpui::{App, EntityId, Global, RenderImage, WeakEntity};
use hyprlayer_core::runtime::image_format::ImageFormat;
use hyprlayer_core::runtime::image_scale::{
    self, DecodeBudget, FULL_MAX_PIXELS, ImageFit, ScaleError,
};
use image::Frame;
use serde_json::{Value, json};

use super::Transcript;

pub(super) const BUDGET_BYTES: usize = 128 << 20;
pub(super) const THUMB_H: f32 = 96.;
pub(super) const PREVIEW_MAX_W: f32 = 560.;
pub(super) const PREVIEW_MAX_H: f32 = 320.;

static DECODES: DecodeBudget = DecodeBudget::new(2);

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

struct Owner {
    view: WeakEntity<Transcript>,
    seen: u64,
}

struct Entry {
    image: Arc<RenderImage>,
    bytes: usize,
    used: u64,
    owners: HashMap<EntityId, Owner>,
}

#[derive(Default)]
pub(super) struct ImageCache {
    entries: HashMap<Key, Entry>,
    order: BTreeMap<u64, Key>,
    bytes: usize,
    tick: u64,
    peak: usize,
    evicted: u64,
    frames: HashMap<EntityId, u64>,
    refused: u64,
}

impl Global for ImageCache {}

fn image_bytes(image: &RenderImage) -> usize {
    image.as_bytes(0).map_or(0, <[u8]>::len)
}

pub(super) fn estimate(tier: Tier, scale: u32) -> usize {
    let s = f64::from(scale) / 100.;
    let pixels = match tier {
        Tier::Thumb => f64::from(PREVIEW_MAX_W) * f64::from(THUMB_H) * s * s,
        Tier::Preview => f64::from(PREVIEW_MAX_W) * f64::from(PREVIEW_MAX_H) * s * s,
        Tier::Full => FULL_MAX_PIXELS as f64,
    };
    pixels as usize * 4
}

impl ImageCache {
    fn frame(&self, owner: EntityId) -> u64 {
        self.frames.get(&owner).copied().unwrap_or_default()
    }

    fn pinned(&self, entry: &Entry) -> bool {
        entry
            .owners
            .iter()
            .any(|(id, owner)| owner.seen + 1 >= self.frame(*id))
    }

    fn pinned_bytes(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| self.pinned(entry))
            .map(|entry| entry.bytes)
            .sum()
    }

    pub(super) fn begin_frame(cx: &mut App, owner: EntityId) {
        *cx.default_global::<Self>().frames.entry(owner).or_default() += 1;
    }

    pub(super) fn may_fetch(cx: &mut App, key: &Key) -> bool {
        key.tier == Tier::Full
            || cx.default_global::<Self>().pinned_bytes() + estimate(key.tier, key.scale)
                <= BUDGET_BYTES
    }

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
        let seen = cache.frame(owner.entity_id());
        cache.entries.get_mut(key).map(|entry| {
            entry.owners.insert(
                owner.entity_id(),
                Owner {
                    view: owner.clone(),
                    seen,
                },
            );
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
        let over: Option<Vec<Key>> = {
            let cache = cx.default_global::<Self>();
            let mut total = cache.bytes + bytes;
            let evictable: Vec<Key> = cache
                .order
                .values()
                .filter(|old| {
                    cache
                        .entries
                        .get(*old)
                        .is_some_and(|e| key.tier == Tier::Full || !cache.pinned(e))
                })
                .take_while(|old| {
                    let fits = total <= BUDGET_BYTES;
                    if !fits {
                        total -= cache.entries.get(*old).map_or(0, |e| e.bytes);
                    }
                    !fits
                })
                .cloned()
                .collect();
            (total <= BUDGET_BYTES).then_some(evictable)
        };
        let Some(over) = over else {
            cx.default_global::<Self>().refused += 1;
            cx.drop_image(image, None);
            return;
        };
        over.iter().for_each(|old| Self::remove(cx, old));
        let cache = cx.default_global::<Self>();
        cache.evicted += over.len() as u64;
        cache.tick += 1;
        let tick = cache.tick;
        let seen = cache.frame(owner.entity_id());
        cache.order.insert(tick, key.clone());
        cache.bytes += bytes;
        cache.entries.insert(
            key,
            Entry {
                image,
                bytes,
                used: tick,
                owners: HashMap::from([(owner.entity_id(), Owner { view: owner, seen })]),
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
        let owners: Vec<WeakEntity<Transcript>> =
            entry.owners.into_values().map(|owner| owner.view).collect();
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
        cache.frames.remove(&owner);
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
            "refused": cache.refused,
            "multiFrame": cache.entries.values().filter(|e| e.image.as_bytes(1).is_some()).count(),
        })
    }
}

pub(super) struct Fetched {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

pub(super) struct Decoded {
    pub image: Arc<RenderImage>,
    pub width: u32,
    pub height: u32,
}

pub(super) fn fit(tier: Tier, scale: f32) -> ImageFit {
    let box_of = |w: f32, h: f32| ImageFit {
        max_width: (w * scale).round() as u32,
        max_height: (h * scale).round() as u32,
    };
    match tier {
        Tier::Thumb => box_of(PREVIEW_MAX_W, THUMB_H),
        Tier::Preview => box_of(PREVIEW_MAX_W, PREVIEW_MAX_H),
        Tier::Full => ImageFit::FULL,
    }
}

pub(super) async fn decode(fetched: Fetched, key: &Key) -> Result<Decoded, ScaleError> {
    if !matches!(
        ImageFormat::sniff(&fetched.bytes),
        Some(ImageFormat::Png | ImageFormat::Jpeg)
    ) {
        return Err(ScaleError::Undecodable);
    }
    let reading = DECODES.header_read().await.ok_or(ScaleError::Undecodable)?;
    let head = image_scale::header(&fetched.bytes, fit(key.tier, key.scale_factor()), 0);
    drop(reading);
    let head = head?;
    let _permit = DECODES
        .acquire(&head)
        .await
        .ok_or(ScaleError::Undecodable)?;
    let mut pixels = image_scale::scale(&fetched.bytes, &head)?;
    drop(fetched.bytes);
    pixels.pixels_mut().for_each(|pixel| pixel.0.swap(0, 2));
    Ok(Decoded {
        image: Arc::new(RenderImage::new(vec![Frame::new(pixels)])),
        width: fetched.width,
        height: fetched.height,
    })
}
