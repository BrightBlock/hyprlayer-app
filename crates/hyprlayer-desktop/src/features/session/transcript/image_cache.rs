use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read as _, Seek as _};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, EntityId, Global, RenderImage};
use hyprlayer_core::runtime::image_format::ImageFormat;
use hyprlayer_core::runtime::image_scale::{
    self, DecodeBudget, FULL_MAX_PIXELS, ImageFit, ScaleError,
};
use image::Frame;
use serde_json::{Value, json};

pub(in crate::features::session) const BUDGET_BYTES: usize = 128 << 20;
pub(in crate::features::session) const THUMB_H: f32 = 96.;
pub(in crate::features::session) const PREVIEW_MAX_W: f32 = 560.;
pub(in crate::features::session) const PREVIEW_MAX_H: f32 = 320.;

static DECODES: DecodeBudget = DecodeBudget::new(2);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub(in crate::features::session) enum Tier {
    Thumb,
    Preview,
    Full,
}

impl Tier {
    pub(super) const ALL: [Self; 3] = [Self::Thumb, Self::Preview, Self::Full];

    fn key(self) -> &'static str {
        match self {
            Self::Thumb => "thumb",
            Self::Preview => "preview",
            Self::Full => "full",
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub(in crate::features::session) struct Picture {
    pub path: Arc<str>,
    pub read: Option<Arc<str>>,
}

impl Picture {
    pub(in crate::features::session) fn file(path: &str) -> Self {
        Self {
            path: Arc::from(path),
            read: None,
        }
    }

    pub(super) fn seen_by(tool_use_id: &str, path: &str) -> Self {
        Self {
            path: Arc::from(path),
            read: Some(Arc::from(tool_use_id)),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(in crate::features::session) struct Key {
    pub session: Arc<str>,
    pub picture: Picture,
    pub tier: Tier,
    pub scale: u32,
}

impl Key {
    pub(in crate::features::session) fn scale_factor(&self) -> f32 {
        self.scale as f32 / 100.
    }
}

pub(in crate::features::session) fn scale_key(scale: f32) -> u32 {
    (scale * 100.).round().max(100.) as u32
}

pub(in crate::features::session) fn tray_key(owner: EntityId, path: &str, scale: u32) -> Key {
    Key {
        session: Arc::from(format!("composer:{owner}")),
        picture: Picture::file(path),
        tier: Tier::Thumb,
        scale: scale.max(100),
    }
}

struct Entry {
    image: Arc<RenderImage>,
    bytes: usize,
    used: u64,
    owners: HashMap<EntityId, u64>,
}

pub(in crate::features::session) type Shown = Rc<dyn Fn(&App) -> bool>;

#[derive(Default)]
pub(in crate::features::session) struct ImageCache {
    entries: HashMap<Key, Entry>,
    order: BTreeMap<u64, Key>,
    bytes: usize,
    tick: u64,
    peak: usize,
    evicted: u64,
    frames: HashMap<EntityId, u64>,
    shown: HashMap<EntityId, Shown>,
    refused: u64,
}

impl Global for ImageCache {}

fn image_bytes(image: &RenderImage) -> usize {
    image.as_bytes(0).map_or(0, <[u8]>::len)
}

fn center(image: &RenderImage) -> Option<String> {
    let size = image.size(0);
    let (w, h) = (
        i32::from(size.width) as usize,
        i32::from(size.height) as usize,
    );
    let at = (h / 2 * w + w / 2) * 4;
    let pixel = image.as_bytes(0)?.get(at..at + 3)?;
    Some(format!("{:02x}{:02x}{:02x}", pixel[2], pixel[1], pixel[0]))
}

pub(in crate::features::session) fn estimate(tier: Tier, scale: u32) -> usize {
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

    fn pinned(&self, entry: &Entry, hidden: &HashSet<EntityId>) -> bool {
        entry
            .owners
            .iter()
            .any(|(id, seen)| !hidden.contains(id) && seen + 1 >= self.frame(*id))
    }

    fn pinned_bytes(&self, hidden: &HashSet<EntityId>) -> usize {
        self.entries
            .values()
            .filter(|entry| self.pinned(entry, hidden))
            .map(|entry| entry.bytes)
            .sum()
    }

    fn hidden(cx: &App) -> HashSet<EntityId> {
        cx.try_global::<Self>()
            .into_iter()
            .flat_map(|cache| cache.shown.iter())
            .filter(|(_, shown)| !shown(cx))
            .map(|(owner, _)| *owner)
            .collect()
    }

    pub(in crate::features::session) fn watch_shown(cx: &mut App, owner: EntityId, shown: Shown) {
        cx.default_global::<Self>().shown.insert(owner, shown);
    }

    pub(in crate::features::session) fn begin_frame(cx: &mut App, owner: EntityId) {
        *cx.default_global::<Self>().frames.entry(owner).or_default() += 1;
    }

    pub(in crate::features::session) fn may_fetch(
        cx: &mut App,
        key: &Key,
        owner: EntityId,
    ) -> bool {
        let hidden = Self::hidden(cx);
        match key.tier == Tier::Full && !hidden.contains(&owner) {
            true => true,
            false => {
                cx.default_global::<Self>().pinned_bytes(&hidden) + estimate(key.tier, key.scale)
                    <= BUDGET_BYTES
            }
        }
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

    pub(in crate::features::session) fn get(
        cx: &mut App,
        key: &Key,
        owner: EntityId,
    ) -> Option<Arc<RenderImage>> {
        let image = Self::peek(cx, key);
        Self::pin(cx, key, owner);
        image
    }

    pub(in crate::features::session) fn peek(cx: &mut App, key: &Key) -> Option<Arc<RenderImage>> {
        let cache = cx.default_global::<Self>();
        cache.entries.get(key).map(|entry| entry.image.clone())
    }

    pub(in crate::features::session) fn pin(cx: &mut App, key: &Key, owner: EntityId) {
        let cache = cx.default_global::<Self>();
        let seen = cache.frame(owner);
        if let Some(entry) = cache.entries.get_mut(key) {
            entry.owners.insert(owner, seen);
            cache.touch(key);
        }
    }

    pub(in crate::features::session) fn contains(cx: &mut App, key: &Key) -> bool {
        cx.default_global::<Self>().entries.contains_key(key)
    }

    pub(in crate::features::session) fn insert(
        cx: &mut App,
        key: Key,
        image: Arc<RenderImage>,
        owner: EntityId,
    ) {
        Self::remove(cx, &key);
        let bytes = image_bytes(&image);
        let hidden = Self::hidden(cx);
        let may_evict_pinned = key.tier == Tier::Full && !hidden.contains(&owner);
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
                        .is_some_and(|e| may_evict_pinned || !cache.pinned(e, &hidden))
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
        let seen = cache.frame(owner);
        cache.order.insert(tick, key.clone());
        cache.bytes += bytes;
        cache.entries.insert(
            key,
            Entry {
                image,
                bytes,
                used: tick,
                owners: HashMap::from([(owner, seen)]),
            },
        );
        cache.peak = cache.peak.max(cache.bytes);
    }

    pub(in crate::features::session) fn remove(cx: &mut App, key: &Key) {
        let cache = cx.default_global::<Self>();
        let Some(entry) = cache.entries.remove(key) else {
            return;
        };
        cache.order.remove(&entry.used);
        cache.bytes -= entry.bytes;
        let owners: Vec<EntityId> = entry.owners.into_keys().collect();
        cx.drop_image(entry.image, None);
        cx.defer(move |cx| owners.into_iter().for_each(|owner| cx.notify(owner)));
    }

    pub(in crate::features::session) fn remove_where(cx: &mut App, keep: impl Fn(&Key) -> bool) {
        let gone: Vec<Key> = cx
            .default_global::<Self>()
            .entries
            .keys()
            .filter(|key| !keep(key))
            .cloned()
            .collect();
        gone.iter().for_each(|key| Self::remove(cx, key));
    }

    pub(in crate::features::session) fn release_owner(cx: &mut App, owner: EntityId) {
        let cache = cx.default_global::<Self>();
        cache.frames.remove(&owner);
        cache.shown.remove(&owner);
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

    pub(in crate::features::session) fn tiers(
        cx: &App,
        session: &str,
        picture: &Picture,
    ) -> Vec<&'static str> {
        let mut tiers: Vec<&'static str> = cx
            .try_global::<Self>()
            .into_iter()
            .flat_map(|cache| cache.entries.keys())
            .filter(|key| &*key.session == session && key.picture == *picture)
            .map(|key| key.tier.key())
            .collect();
        tiers.sort_unstable();
        tiers
    }

    pub(in crate::features::session) fn colors(
        cx: &App,
        session: &str,
        picture: &Picture,
    ) -> Value {
        cx.try_global::<Self>()
            .into_iter()
            .flat_map(|cache| cache.entries.iter())
            .filter(|(key, _)| &*key.session == session && key.picture == *picture)
            .map(|(key, entry)| (key.tier.key().to_string(), json!(center(&entry.image))))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    pub(in crate::features::session) fn dump(cx: &App) -> Value {
        let Some(cache) = cx.try_global::<Self>() else {
            return json!({ "bytes": 0, "budget": BUDGET_BYTES, "entries": 0 });
        };
        json!({
            "bytes": cache.bytes,
            "budget": BUDGET_BYTES,
            "peak": cache.peak,
            "entries": cache.entries.len(),
            "pinned": cache.pinned_bytes(&Self::hidden(cx)),
            "evicted": cache.evicted,
            "refused": cache.refused,
            "multiFrame": cache.entries.values().filter(|e| e.image.as_bytes(1).is_some()).count(),
        })
    }
}

pub(in crate::features::session) struct Fetched {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

pub(in crate::features::session) fn fit(tier: Tier, scale: f32) -> ImageFit {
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

pub(in crate::features::session) async fn read_source(path: &Path, max: u64) -> Option<Vec<u8>> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut magic = [0; 16];
    let read = file.read(&mut magic).ok()?;
    let decodable = matches!(
        ImageFormat::sniff(&magic[..read]),
        Some(ImageFormat::Png | ImageFormat::Jpeg)
    );
    if len > max || !decodable {
        return None;
    }
    let _reading = DECODES.header_read(len).await?;
    file.rewind().ok()?;
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(len).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

pub(in crate::features::session) async fn decode(
    fetched: &Fetched,
    key: &Key,
) -> Result<Arc<RenderImage>, ScaleError> {
    if !matches!(
        ImageFormat::sniff(&fetched.bytes),
        Some(ImageFormat::Png | ImageFormat::Jpeg)
    ) {
        return Err(ScaleError::Undecodable);
    }
    let reading = DECODES
        .header_read(fetched.bytes.len() as u64)
        .await
        .ok_or(ScaleError::Undecodable)?;
    let held = fetched.bytes.len() as u64;
    let head = image_scale::header(&fetched.bytes, fit(key.tier, key.scale_factor()), held);
    drop(reading);
    let head = head?;
    let _permit = DECODES
        .acquire(&head)
        .await
        .ok_or(ScaleError::Undecodable)?;
    let mut pixels = image_scale::scale(&fetched.bytes, &head)?;
    pixels.pixels_mut().for_each(|pixel| pixel.0.swap(0, 2));
    Ok(Arc::new(RenderImage::new(vec![Frame::new(pixels)])))
}
