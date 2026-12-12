//! Raster pictures (project avatars, app icons) resampled to the device pixels they cover. The
//! GPU only samples bilinearly with no mipmaps, so `img` skips source pixels when it minifies.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use gpui::{
    canvas, px, AnyElement, App, Corners, Global, Image, IntoElement, ParentElement as _, Rems,
    RenderImage, RenderOnce, Styled as _, Window,
};
use image::imageops::{self, FilterType};
use image::{Frame, RgbaImage};

use crate::scale::{device_pixels, zpx};

/// Distinct (picture, size) pairs kept before the cache starts over; a zoom step or a second
/// display adds one per picture.
const MAX_CACHED: usize = 256;

#[derive(Default)]
struct Resampled {
    map: HashMap<(u64, u32), Option<Arc<RenderImage>>>,
    order: VecDeque<(u64, u32)>,
}

impl Global for Resampled {}

/// `source` covering a `size` square (CSS pixels, so it follows zoom) with `radius` corners, or
/// `fallback` when its bytes don't decode.
pub fn picture(
    source: Arc<Image>,
    size: f32,
    radius: f32,
    fallback: impl FnOnce() -> AnyElement + 'static,
) -> Picture {
    Picture {
        source,
        size: zpx(size),
        radius: zpx(radius),
        fallback: Box::new(fallback),
    }
}

#[derive(IntoElement)]
pub struct Picture {
    source: Arc<Image>,
    size: Rems,
    radius: Rems,
    fallback: Box<dyn FnOnce() -> AnyElement>,
}

impl RenderOnce for Picture {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scale = window.scale_factor();
        let device = device_pixels(self.size.to_pixels(window.rem_size()), window);
        let Some(image) = resampled(&self.source, device as u32, window, cx) else {
            return (self.fallback)();
        };
        let side = px(device / scale);
        let radius = self.radius.to_pixels(window.rem_size());
        gpui::div()
            .flex_none()
            .size(side)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let _ = window.paint_image(
                            bounds,
                            bounds,
                            Corners::all(radius),
                            image,
                            0,
                            false,
                        );
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }
}

fn resampled(
    source: &Image,
    side: u32,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    let key = (source.id(), side);
    if let Some(found) = cx.default_global::<Resampled>().map.get(&key) {
        return found.clone();
    }
    let made = source
        .to_image_data(cx.svg_renderer())
        .ok()
        .and_then(|decoded| {
            let size = decoded.size(0);
            let pixels = RgbaImage::from_raw(
                size.width.0 as u32,
                size.height.0 as u32,
                decoded.as_bytes(0)?.to_vec(),
            )?;
            Some(Arc::new(RenderImage::new(vec![Frame::new(cover(
                pixels, side,
            ))])))
        });
    let cache = cx.default_global::<Resampled>();
    while cache.map.len() >= MAX_CACHED {
        let Some(oldest) = cache.order.pop_front() else {
            break;
        };
        if let Some(Some(image)) = cache.map.remove(&oldest) {
            let _ = window.drop_image(image);
        }
    }
    cache.order.push_back(key);
    cache.map.insert(key, made.clone());
    made
}

/// The centre square of `source` (`object-fit: cover`) at `side` pixels, filtered with colour
/// weighted by alpha so transparent pixels don't fringe the edges.
fn cover(mut source: RgbaImage, side: u32) -> RgbaImage {
    let (width, height) = source.dimensions();
    let edge = width.min(height).max(1);
    for pixel in source.pixels_mut() {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    let square = imageops::crop_imm(&source, (width - edge) / 2, (height - edge) / 2, edge, edge);
    let mut scaled = imageops::resize(&*square, side, side, FilterType::CatmullRom);
    for pixel in scaled.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = (u32::from(*channel) * 255 + alpha / 2)
                .checked_div(alpha)
                .map_or(0, |straight| straight.min(255) as u8);
        }
    }
    scaled
}
