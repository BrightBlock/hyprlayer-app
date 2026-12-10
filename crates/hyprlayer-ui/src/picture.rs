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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{div, point, size, ImageFormat, InteractiveElement as _, TestAppContext};
    use image::Rgba;

    const SQUARE: &[u8] =
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64"/></svg>"#;

    #[gpui::test]
    fn a_picture_lays_out_like_any_box_of_its_size(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        let source = Arc::new(Image::from_bytes(ImageFormat::Svg, SQUARE.to_vec()));
        for scale in [1.0, 1.25, 1.5, 2.0] {
            cx.simulate_scale_factor_change(scale);
            for side in [16.0, 20.0, 22.0] {
                let source = source.clone();
                cx.draw(point(px(0.), px(0.)), size(px(200.), px(200.)), |_, _| {
                    div()
                        .flex()
                        .items_start()
                        .child(
                            div()
                                .flex()
                                .debug_selector(|| "picture".into())
                                .child(picture(source, side, 4.0, || div().into_any_element())),
                        )
                        .child(div().debug_selector(|| "box".into()).size(zpx(side)))
                });
                let drawn = cx.debug_bounds("picture").unwrap().size;
                let plain = cx.debug_bounds("box").unwrap().size;
                assert_eq!(drawn, plain, "{side}px at {scale}x");
            }
        }
    }

    #[test]
    fn minifying_averages_every_source_pixel() {
        let checker = RgbaImage::from_fn(64, 64, |x, y| {
            let v = if (x + y) % 2 == 0 { 255 } else { 0 };
            Rgba([v, v, v, 255])
        });
        let small = cover(checker, 16);
        assert_eq!(small.dimensions(), (16, 16));
        assert!(small.pixels().all(|p| (120..=135).contains(&p[0])));
    }

    #[test]
    fn transparent_pixels_do_not_tint_the_edge() {
        let half = RgbaImage::from_fn(64, 64, |x, _| match x < 32 {
            true => Rgba([200, 0, 0, 255]),
            false => Rgba([0, 255, 0, 0]),
        });
        let small = cover(half, 15);
        assert!(small.pixels().filter(|p| p[3] > 8).all(|p| p[1] == 0));
    }

    #[test]
    fn a_wide_source_covers_the_square_from_its_centre() {
        let bands = RgbaImage::from_fn(96, 32, |x, _| match (32..64).contains(&x) {
            true => Rgba([255, 255, 255, 255]),
            false => Rgba([0, 0, 0, 255]),
        });
        assert!(cover(bands, 32).pixels().all(|p| p[0] == 255));
    }
}
