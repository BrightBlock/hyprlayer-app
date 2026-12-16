use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, PoisonError};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::metadata::Orientation;
use image::{
    DynamicImage, GrayAlphaImage, GrayImage, ImageDecoder, ImageEncoder, ImageReader, Limits,
    RgbImage, RgbaImage,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, Semaphore, SemaphorePermit};
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use super::image_format::ImageFormat;

pub const FULL_MAX_EDGE: u32 = 4096;
pub const FULL_MAX_PIXELS: u64 = 16_000_000;
pub const DECODE_MEMORY_MB: u32 = 192;
pub const TRANSFER_MEMORY_MB: u32 = 64;
pub const MAX_SOURCE_PIXELS: u64 = 100_000_000;
const MB: u64 = 1 << 20;
const DCT_SCALES: [u32; 4] = [8, 4, 2, 1];
const WHOLE_JPEG_MAX_BYTES: u64 = (DECODE_MEMORY_MB as u64 / 2) * MB;
const DECODE_MEMORY: u64 = DECODE_MEMORY_MB as u64 * MB;
const METADATA_BYTES: u64 = 8 * MB;
const JPEG_DECODER_WORKERS: u64 = 4 * MB;
const SMALL_DECODE_BYTES: u64 = 16 * MB;
const SMALL_DECODE_LANES: usize = 2;
const WEBP_LOSSY_WORKING: u64 = 2;
const WEBP_ALPHA_WORKING: u64 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageFit {
    pub max_width: u32,
    pub max_height: u32,
}

impl ImageFit {
    pub const FULL: Self = Self {
        max_width: FULL_MAX_EDGE,
        max_height: FULL_MAX_EDGE,
    };

    pub fn fitted(self, width: u32, height: u32) -> (u32, u32) {
        let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
        let edge = f64::from(self.max_width.clamp(1, FULL_MAX_EDGE)) / w;
        let tall = f64::from(self.max_height.clamp(1, FULL_MAX_EDGE)) / h;
        let pixels = (FULL_MAX_PIXELS as f64 / (w * h)).sqrt();
        let fit = edge.min(tall).min(pixels).min(1.);
        (
            ((w * fit).round() as u32).max(1),
            ((h * fit).round() as u32).max(1),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleError {
    TooLarge,
    Undecodable,
}

#[derive(Debug, Clone, Copy)]
enum Source {
    Jpeg {
        dct: u32,
        components: u64,
    },
    WholeJpeg {
        decoded_bytes: u64,
    },
    Png {
        decoded_bytes: u64,
    },
    Gif {
        canvas: bool,
    },
    Whole {
        format: image::ImageFormat,
        decoded_bytes: u64,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub width: u32,
    pub height: u32,
    raw: (u32, u32),
    orientation: Orientation,
    source: Source,
    target: (u32, u32),
    peak: u64,
    held: u64,
}

fn reservation(held: u64, peak: u64) -> u64 {
    held + peak
}

fn within_budget(held: u64, peak: u64) -> bool {
    reservation(held, peak) <= DECODE_MEMORY
}

fn guarded<T>(decode: impl FnOnce() -> Result<T, ScaleError>) -> Result<T, ScaleError> {
    catch_unwind(AssertUnwindSafe(decode)).unwrap_or(Err(ScaleError::Undecodable))
}

fn turned(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

fn oriented((w, h): (u32, u32), orientation: Orientation) -> (u32, u32) {
    match turned(orientation) {
        true => (h, w),
        false => (w, h),
    }
}

fn scaled(len: u32, dct: u32) -> u32 {
    len.div_ceil(dct)
}

fn area((w, h): (u32, u32)) -> u64 {
    u64::from(w) * u64::from(h)
}

fn output_bytes(size: (u32, u32)) -> u64 {
    area(size) * 4
}

fn within_source_limit(raw: (u32, u32)) -> Result<(u32, u32), ScaleError> {
    match raw.0 > 0 && raw.1 > 0 && area(raw) <= MAX_SOURCE_PIXELS {
        true => Ok(raw),
        false => Err(ScaleError::TooLarge),
    }
}

impl Header {
    pub fn peak_bytes(&self) -> u64 {
        self.peak
    }

    pub fn reservation(&self) -> u64 {
        reservation(self.held, self.peak)
    }

    pub fn target(&self) -> (u32, u32) {
        self.target
    }

    pub fn fits_as_is(&self) -> bool {
        self.orientation == Orientation::NoTransforms && self.target == (self.width, self.height)
    }

    pub fn output_bytes(&self) -> u64 {
        output_bytes(self.target)
    }
}

struct Shape {
    raw: (u32, u32),
    orientation: Orientation,
    fit: ImageFit,
}

impl Shape {
    fn size(&self) -> (u32, u32) {
        oriented(self.raw, self.orientation)
    }

    fn target(&self) -> (u32, u32) {
        let (w, h) = self.size();
        self.fit.fitted(w, h)
    }

    fn header(&self, source: Source, peak: u64, held: u64) -> Result<Header, ScaleError> {
        let (width, height) = self.size();
        match within_budget(held, peak) {
            true => Ok(Header {
                width,
                height,
                raw: self.raw,
                orientation: self.orientation,
                source,
                target: self.target(),
                peak,
                held,
            }),
            false => Err(ScaleError::TooLarge),
        }
    }

    fn whole_peak(&self, decoded_bytes: u64, working: u64) -> u64 {
        let target = self.target();
        let per_pixel = decoded_bytes.div_ceil(area(self.raw).max(1));
        let resized = match target == self.size() {
            true => 0,
            false => area(target) * per_pixel,
        };
        let kept = if resized == 0 { decoded_bytes } else { resized };
        let rotation = if turned(self.orientation) { kept } else { 0 };
        (decoded_bytes + working + resized)
            .max(kept + rotation)
            .max(kept + output_bytes(target))
            + MB
    }
}

pub fn header(bytes: &[u8], fit: ImageFit, held: u64) -> Result<Header, ScaleError> {
    guarded(|| match ImageFormat::sniff(bytes) {
        Some(ImageFormat::Png) => png_header(bytes, fit, held),
        Some(ImageFormat::Jpeg) => jpeg_header(bytes, fit, held),
        Some(ImageFormat::Gif) => gif_header(bytes, fit, held),
        Some(ImageFormat::Webp) => webp_header(bytes, fit, held),
        None => Err(ScaleError::Undecodable),
    })
}

pub fn dimensions(bytes: &[u8]) -> Result<(u32, u32), ScaleError> {
    guarded(|| {
        let shape = match ImageFormat::sniff(bytes) {
            Some(ImageFormat::Png) => png_shape(bytes, ImageFit::FULL)?.0,
            Some(ImageFormat::Jpeg) => return jpeg_dimensions(bytes),
            Some(ImageFormat::Gif) => gif_shape(bytes, ImageFit::FULL)?.0,
            Some(ImageFormat::Webp) => webp_shape(bytes, ImageFit::FULL)?.0,
            None => return Err(ScaleError::Undecodable),
        };
        Ok(shape.size())
    })
}

fn exif_orientation(exif: Option<&[u8]>) -> Orientation {
    exif.and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms)
}

fn png_decoder(bytes: &[u8]) -> png::Decoder<Cursor<&[u8]>> {
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits {
            bytes: METADATA_BYTES as usize,
        },
    );
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    decoder
}

fn png_shape(bytes: &[u8], fit: ImageFit) -> Result<(Shape, u64), ScaleError> {
    let reader = png_decoder(bytes)
        .read_info()
        .map_err(|_| ScaleError::Undecodable)?;
    let info = reader.info();
    let raw = (info.width, info.height);
    let orientation = exif_orientation(info.exif_metadata.as_deref());
    let decoded = reader.output_buffer_size().ok_or(ScaleError::TooLarge)? as u64;
    Ok((
        Shape {
            raw,
            orientation,
            fit,
        },
        decoded,
    ))
}

fn png_header(bytes: &[u8], fit: ImageFit, held: u64) -> Result<Header, ScaleError> {
    let (shape, decoded_bytes) = png_shape(bytes, fit)?;
    within_source_limit(shape.raw)?;
    let peak = shape.whole_peak(decoded_bytes, METADATA_BYTES);
    shape.header(Source::Png { decoded_bytes }, peak, held)
}

fn png_pixels(bytes: &[u8], decoded_bytes: u64) -> Result<DynamicImage, ScaleError> {
    let mut reader = png_decoder(bytes)
        .read_info()
        .map_err(|_| ScaleError::Undecodable)?;
    let size = reader.output_buffer_size().ok_or(ScaleError::TooLarge)?;
    if size as u64 > decoded_bytes {
        return Err(ScaleError::TooLarge);
    }
    let mut buffer = vec![0; size];
    let frame = reader
        .next_frame(&mut buffer)
        .map_err(|_| ScaleError::Undecodable)?;
    buffer.truncate(frame.buffer_size());
    let (w, h) = (frame.width, frame.height);
    let image = match frame.color_type {
        png::ColorType::Grayscale => GrayImage::from_raw(w, h, buffer).map(DynamicImage::from),
        png::ColorType::GrayscaleAlpha => {
            GrayAlphaImage::from_raw(w, h, buffer).map(DynamicImage::from)
        }
        png::ColorType::Rgb => RgbImage::from_raw(w, h, buffer).map(DynamicImage::from),
        png::ColorType::Rgba => RgbaImage::from_raw(w, h, buffer).map(DynamicImage::from),
        png::ColorType::Indexed => None,
    };
    image.ok_or(ScaleError::Undecodable)
}

struct JpegInfo {
    components: u64,
    progressive: bool,
}

fn dct_frame(
    decoder: &mut jpeg_decoder::Decoder<Cursor<&[u8]>>,
) -> Result<((u32, u32), JpegInfo), ScaleError> {
    decoder.read_info().map_err(|_| ScaleError::Undecodable)?;
    let info = decoder.info().ok_or(ScaleError::Undecodable)?;
    let progressive = match info.coding_process {
        jpeg_decoder::CodingProcess::DctSequential => false,
        jpeg_decoder::CodingProcess::DctProgressive => true,
        jpeg_decoder::CodingProcess::Lossless => return Err(ScaleError::Undecodable),
    };
    let components = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => 1,
        jpeg_decoder::PixelFormat::RGB24 => 3,
        jpeg_decoder::PixelFormat::CMYK32 => 4,
        jpeg_decoder::PixelFormat::L16 => return Err(ScaleError::Undecodable),
    };
    Ok((
        (u32::from(info.width), u32::from(info.height)),
        JpegInfo {
            components,
            progressive,
        },
    ))
}

fn jpeg_shape(bytes: &[u8], fit: ImageFit) -> Result<(Shape, JpegInfo), ScaleError> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    let (raw, info) = dct_frame(&mut decoder)?;
    let orientation = exif_orientation(decoder.exif_data());
    Ok((
        Shape {
            raw,
            orientation,
            fit,
        },
        info,
    ))
}

fn zune_decoder(bytes: &[u8], max: (u32, u32)) -> zune_jpeg::JpegDecoder<ZCursor<&[u8]>> {
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(max.0 as usize)
        .set_max_height(max.1 as usize);
    zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options)
}

fn zune_output(input: ColorSpace) -> ColorSpace {
    match input {
        ColorSpace::RGB | ColorSpace::RGBA | ColorSpace::Luma | ColorSpace::LumaA => input,
        _ => ColorSpace::RGB,
    }
}

fn zune_shape(bytes: &[u8], fit: ImageFit) -> Result<(Shape, JpegInfo, u64), ScaleError> {
    let edge = u32::from(u16::MAX);
    let mut decoder = zune_decoder(bytes, (edge, edge));
    decoder
        .decode_headers()
        .map_err(|_| ScaleError::Undecodable)?;
    let info = decoder.info().ok_or(ScaleError::Undecodable)?;
    let input = decoder.input_colorspace().ok_or(ScaleError::Undecodable)?;
    let raw = (u32::from(info.width), u32::from(info.height));
    let orientation = exif_orientation(decoder.exif().map(Vec::as_slice));
    let decoded_bytes = area(raw) * zune_output(input).num_components() as u64;
    Ok((
        Shape {
            raw,
            orientation,
            fit,
        },
        JpegInfo {
            components: u64::from(info.components),
            progressive: info.sof.is_progressive(),
        },
        decoded_bytes,
    ))
}

fn coefficient_bytes(shape: &Shape, info: &JpegInfo) -> u64 {
    match info.progressive {
        true => area(shape.raw) * info.components * 2,
        false => 0,
    }
}

fn jpeg_peak(shape: &Shape, info: &JpegInfo, dct: u32) -> u64 {
    let decoded = (scaled(shape.raw.0, dct), scaled(shape.raw.1, dct));
    let target_raw = oriented(shape.target(), shape.orientation);
    let target = (target_raw.0.min(decoded.0), target_raw.1.min(decoded.1));
    let samples = area(decoded);
    let planes = samples * info.components;
    let decoder_out = samples * info.components;
    let pixels = samples * if info.components == 1 { 1 } else { 3 };
    let converted = match info.components {
        4 => decoder_out + pixels,
        _ => pixels,
    };
    let resized = match target == decoded {
        true => 0,
        false => area(target) * 3,
    };
    let kept = if resized == 0 { pixels } else { resized };
    let rotation = if turned(shape.orientation) { kept } else { 0 };
    (coefficient_bytes(shape, info) + planes + decoder_out)
        .max(converted)
        .max(pixels + resized)
        .max(kept + rotation)
        .max(kept + output_bytes(target))
        + JPEG_DECODER_WORKERS
}

fn jpeg_header(bytes: &[u8], fit: ImageFit, held: u64) -> Result<Header, ScaleError> {
    whole_jpeg(bytes, fit, held).or_else(|_| {
        let (shape, info) = jpeg_shape(bytes, fit)?;
        within_source_limit(shape.raw)?;
        scaled_jpeg(&shape, &info, held)
    })
}

fn jpeg_dimensions(bytes: &[u8]) -> Result<(u32, u32), ScaleError> {
    zune_shape(bytes, ImageFit::FULL)
        .map(|(shape, _, _)| shape)
        .or_else(|_| jpeg_shape(bytes, ImageFit::FULL).map(|(shape, _)| shape))
        .map(|shape| shape.size())
}

fn whole_jpeg(bytes: &[u8], fit: ImageFit, held: u64) -> Result<Header, ScaleError> {
    let (shape, info, decoded_bytes) = zune_shape(bytes, fit)?;
    within_source_limit(shape.raw)?;
    let mcu_rows = u64::from(shape.raw.0) * 64 * info.components;
    let working =
        coefficient_bytes(&shape, &info) + area(shape.raw) * info.components / 16 + mcu_rows;
    let peak = shape.whole_peak(decoded_bytes, working);
    match peak <= WHOLE_JPEG_MAX_BYTES {
        true => shape.header(Source::WholeJpeg { decoded_bytes }, peak, held),
        false => Err(ScaleError::TooLarge),
    }
}

fn whole_jpeg_pixels(
    bytes: &[u8],
    head: &Header,
    decoded_bytes: u64,
) -> Result<DynamicImage, ScaleError> {
    let mut decoder = zune_decoder(bytes, head.raw);
    decoder
        .decode_headers()
        .map_err(|_| ScaleError::Undecodable)?;
    let output = zune_output(decoder.input_colorspace().ok_or(ScaleError::Undecodable)?);
    decoder.set_options(decoder.options().jpeg_set_out_colorspace(output));
    let (w, h) = head.raw;
    let size = decoder.output_buffer_size().ok_or(ScaleError::TooLarge)?;
    if decoder.dimensions() != Some((w as usize, h as usize)) || size as u64 > decoded_bytes {
        return Err(ScaleError::Undecodable);
    }
    let mut buffer = vec![0; size];
    decoder
        .decode_into(&mut buffer)
        .map_err(|_| ScaleError::Undecodable)?;
    let image = match output {
        ColorSpace::Luma => GrayImage::from_raw(w, h, buffer).map(DynamicImage::from),
        ColorSpace::LumaA => GrayAlphaImage::from_raw(w, h, buffer).map(DynamicImage::from),
        ColorSpace::RGB => RgbImage::from_raw(w, h, buffer).map(DynamicImage::from),
        ColorSpace::RGBA => RgbaImage::from_raw(w, h, buffer).map(DynamicImage::from),
        _ => None,
    };
    image.ok_or(ScaleError::Undecodable)
}

fn scaled_jpeg(shape: &Shape, info: &JpegInfo, held: u64) -> Result<Header, ScaleError> {
    let (rw, rh) = oriented(shape.target(), shape.orientation);
    let covering = DCT_SCALES
        .into_iter()
        .find(|dct| scaled(shape.raw.0, *dct) >= rw && scaled(shape.raw.1, *dct) >= rh)
        .unwrap_or(1);
    let dct = DCT_SCALES
        .into_iter()
        .filter(|dct| *dct >= covering)
        .rev()
        .find(|dct| within_budget(held, jpeg_peak(shape, info, *dct)))
        .ok_or(ScaleError::TooLarge)?;
    let decoded = oriented(
        (scaled(shape.raw.0, dct), scaled(shape.raw.1, dct)),
        shape.orientation,
    );
    let (width, height) = shape.size();
    let target = shape.target();
    Ok(Header {
        width,
        height,
        raw: shape.raw,
        orientation: shape.orientation,
        source: Source::Jpeg {
            dct,
            components: info.components,
        },
        target: (target.0.min(decoded.0), target.1.min(decoded.1)),
        peak: jpeg_peak(shape, info, dct),
        held,
    })
}

fn jpeg_pixels(
    bytes: &[u8],
    head: &Header,
    dct: u32,
    components: u64,
) -> Result<DynamicImage, ScaleError> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.set_max_decoding_buffer_size(usize::try_from(head.peak).unwrap_or(usize::MAX));
    let (raw, info) = dct_frame(&mut decoder)?;
    if raw != head.raw || info.components != components {
        return Err(ScaleError::Undecodable);
    }
    let want = (scaled(head.raw.0, dct), scaled(head.raw.1, dct));
    decoder
        .scale(want.0 as u16, want.1 as u16)
        .map_err(|_| ScaleError::Undecodable)?;
    let pixels = decoder.decode().map_err(|_| ScaleError::Undecodable)?;
    let info = decoder.info().ok_or(ScaleError::Undecodable)?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    if (w, h) != want {
        return Err(ScaleError::Undecodable);
    }
    let image = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => GrayImage::from_raw(w, h, pixels).map(DynamicImage::from),
        jpeg_decoder::PixelFormat::RGB24 => {
            RgbImage::from_raw(w, h, pixels).map(DynamicImage::from)
        }
        jpeg_decoder::PixelFormat::CMYK32 => {
            RgbImage::from_raw(w, h, cmyk_to_rgb(&pixels)).map(DynamicImage::from)
        }
        jpeg_decoder::PixelFormat::L16 => None,
    };
    image.ok_or(ScaleError::Undecodable)
}

fn cmyk_to_rgb(pixels: &[u8]) -> Vec<u8> {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[c, m, y, k]| {
            let white = 255 - u32::from(*k);
            [c, m, y].map(|ink| ((255 - u32::from(*ink)) * white / 255) as u8)
        })
        .collect()
}

fn gif_options(frame_bytes: u64) -> gif::DecodeOptions {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    options.set_memory_limit(
        std::num::NonZeroU64::new(frame_bytes)
            .map_or(gif::MemoryLimit::Unlimited, gif::MemoryLimit::Bytes),
    );
    options
}

struct GifFrame {
    left: u32,
    top: u32,
    size: (u32, u32),
}

fn gif_shape(bytes: &[u8], fit: ImageFit) -> Result<(Shape, GifFrame), ScaleError> {
    let mut decoder = gif_options(METADATA_BYTES)
        .read_info(Cursor::new(bytes))
        .map_err(|_| ScaleError::Undecodable)?;
    let canvas = (u32::from(decoder.width()), u32::from(decoder.height()));
    let frame = decoder
        .next_frame_info()
        .map_err(|_| ScaleError::Undecodable)?
        .ok_or(ScaleError::Undecodable)?;
    let frame = GifFrame {
        left: u32::from(frame.left),
        top: u32::from(frame.top),
        size: (u32::from(frame.width), u32::from(frame.height)),
    };
    Ok((
        Shape {
            raw: canvas,
            orientation: Orientation::NoTransforms,
            fit,
        },
        frame,
    ))
}

fn gif_header(bytes: &[u8], fit: ImageFit, held: u64) -> Result<Header, ScaleError> {
    let (shape, frame) = gif_shape(bytes, fit)?;
    within_source_limit(shape.raw)?;
    within_source_limit(frame.size)?;
    let canvas = (frame.left, frame.top, frame.size) != (0, 0, shape.raw);
    let frame_bytes = output_bytes(frame.size);
    let indices = area(frame.size);
    let peak = match canvas {
        true => shape.whole_peak(output_bytes(shape.raw), frame_bytes + indices),
        false => shape.whole_peak(frame_bytes, indices),
    };
    shape.header(Source::Gif { canvas }, peak, held)
}

fn gif_pixels(bytes: &[u8], head: &Header, canvas: bool) -> Result<DynamicImage, ScaleError> {
    let (_, frame) = gif_shape(bytes, ImageFit::FULL)?;
    let frame_bytes = output_bytes(frame.size);
    let mut decoder = gif_options(frame_bytes)
        .read_info(Cursor::new(bytes))
        .map_err(|_| ScaleError::Undecodable)?;
    let info = decoder
        .next_frame_info()
        .map_err(|_| ScaleError::Undecodable)?
        .ok_or(ScaleError::Undecodable)?;
    if (u32::from(info.width), u32::from(info.height)) != frame.size {
        return Err(ScaleError::Undecodable);
    }
    let mut buffer = vec![0; usize::try_from(frame_bytes).map_err(|_| ScaleError::TooLarge)?];
    decoder
        .read_into_buffer(&mut buffer)
        .map_err(|_| ScaleError::Undecodable)?;
    let pixels =
        RgbaImage::from_raw(frame.size.0, frame.size.1, buffer).ok_or(ScaleError::Undecodable)?;
    Ok(DynamicImage::ImageRgba8(match canvas {
        false => pixels,
        true => {
            let mut whole = RgbaImage::new(head.raw.0, head.raw.1);
            image::imageops::replace(
                &mut whole,
                &pixels,
                i64::from(frame.left),
                i64::from(frame.top),
            );
            whole
        }
    }))
}

fn riff_chunks(bytes: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut at = 12usize;
    std::iter::from_fn(move || {
        let head = bytes.get(at..at.checked_add(8)?)?;
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let data = bytes.get(at + 8..(at + 8).checked_add(size)?)?;
        at = at.checked_add(8 + size + size % 2)?;
        Some(([head[0], head[1], head[2], head[3]], data))
    })
    .take(64)
}

fn le24(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | u32::from(bytes[1]) << 8 | u32::from(bytes[2]) << 16
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WebpKind {
    Lossy,
    LossyAlpha,
}

fn vp8_size(data: &[u8]) -> (u32, u32) {
    (
        u32::from(u16::from_le_bytes([data[6], data[7]]) & 0x3fff),
        u32::from(u16::from_le_bytes([data[8], data[9]]) & 0x3fff),
    )
}

fn webp_frame(bytes: &[u8]) -> Result<((u32, u32), WebpKind), ScaleError> {
    let chunks: Vec<([u8; 4], &[u8])> = riff_chunks(bytes).collect();
    let canvas = match chunks.first() {
        Some((tag, data)) if tag == b"VP8X" && data.len() >= 10 && data[0] & 0x02 == 0 => {
            Some((le24(&data[4..7]) + 1, le24(&data[7..10]) + 1))
        }
        Some(([b'V', b'P', b'8', b'X'], _)) => return Err(ScaleError::Undecodable),
        _ => None,
    };
    let unbounded = chunks.iter().any(|(tag, data)| match tag {
        b"ANIM" | b"ANMF" | b"VP8L" => true,
        b"ALPH" => data.first().is_none_or(|flags| flags & 0x03 != 0),
        _ => false,
    });
    if unbounded {
        return Err(ScaleError::Undecodable);
    }
    let alpha = chunks.iter().any(|(tag, _)| tag == b"ALPH");
    let size = chunks
        .iter()
        .find_map(|(tag, data)| (tag == b"VP8 " && data.len() >= 10).then(|| vp8_size(data)))
        .ok_or(ScaleError::Undecodable)?;
    let kind = match alpha {
        true => WebpKind::LossyAlpha,
        false => WebpKind::Lossy,
    };
    match canvas {
        Some(canvas) if canvas != size => Err(ScaleError::Undecodable),
        _ => Ok((size, kind)),
    }
}

fn image_reader(
    bytes: &[u8],
    format: image::ImageFormat,
    max_alloc: u64,
) -> ImageReader<Cursor<&[u8]>> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    reader
}

fn webp_shape(bytes: &[u8], fit: ImageFit) -> Result<(Shape, (u64, WebpKind)), ScaleError> {
    let (size, kind) = webp_frame(bytes)?;
    let mut decoder = image_reader(bytes, image::ImageFormat::WebP, METADATA_BYTES)
        .into_decoder()
        .map_err(|_| ScaleError::Undecodable)?;
    if decoder.dimensions() != size {
        return Err(ScaleError::Undecodable);
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    Ok((
        Shape {
            raw: size,
            orientation,
            fit,
        },
        (decoder.total_bytes(), kind),
    ))
}

fn webp_header(bytes: &[u8], fit: ImageFit, held: u64) -> Result<Header, ScaleError> {
    let (shape, (decoded_bytes, kind)) = webp_shape(bytes, fit)?;
    within_source_limit(shape.raw)?;
    let per_pixel = match kind {
        WebpKind::Lossy => WEBP_LOSSY_WORKING,
        WebpKind::LossyAlpha => WEBP_ALPHA_WORKING,
    };
    let peak = shape.whole_peak(decoded_bytes, area(shape.raw) * per_pixel);
    shape.header(
        Source::Whole {
            format: image::ImageFormat::WebP,
            decoded_bytes,
        },
        peak,
        held,
    )
}

fn whole_pixels(
    bytes: &[u8],
    head: &Header,
    format: image::ImageFormat,
    decoded_bytes: u64,
) -> Result<DynamicImage, ScaleError> {
    let decoder = image_reader(bytes, format, decoded_bytes + METADATA_BYTES)
        .into_decoder()
        .map_err(|_| ScaleError::Undecodable)?;
    if decoder.dimensions() != head.raw || decoder.total_bytes() > decoded_bytes {
        return Err(ScaleError::Undecodable);
    }
    DynamicImage::from_decoder(decoder).map_err(|_| ScaleError::Undecodable)
}

pub fn scale(bytes: &[u8], head: &Header) -> Result<RgbaImage, ScaleError> {
    scale_image(bytes, head).map(DynamicImage::into_rgba8)
}

pub fn scale_image(bytes: &[u8], head: &Header) -> Result<DynamicImage, ScaleError> {
    guarded(|| {
        let source = match head.source {
            Source::Jpeg { dct, components } => jpeg_pixels(bytes, head, dct, components)?,
            Source::WholeJpeg { decoded_bytes } => whole_jpeg_pixels(bytes, head, decoded_bytes)?,
            Source::Png { decoded_bytes } => png_pixels(bytes, decoded_bytes)?,
            Source::Gif { canvas } => gif_pixels(bytes, head, canvas)?,
            Source::Whole {
                format,
                decoded_bytes,
            } => whole_pixels(bytes, head, format, decoded_bytes)?,
        };
        let (tw, th) = oriented(head.target, head.orientation);
        let mut sized = match (tw, th) == (source.width(), source.height()) {
            true => source,
            false => {
                let resized = source.thumbnail_exact(tw, th);
                drop(source);
                resized
            }
        };
        sized.apply_orientation(head.orientation);
        Ok(sized)
    })
}

pub fn encode_jpeg(image: &DynamicImage, quality: u8) -> Result<Vec<u8>, ScaleError> {
    let mut out = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut out, quality);
    let written = match image {
        DynamicImage::ImageLuma8(gray) => gray.write_with_encoder(encoder),
        DynamicImage::ImageRgb8(rgb) => rgb.write_with_encoder(encoder),
        other => other.to_rgb8().write_with_encoder(encoder),
    };
    written.map_err(|_| ScaleError::Undecodable)?;
    Ok(out)
}

pub fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, ScaleError> {
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| ScaleError::Undecodable)?;
    Ok(out)
}

pub struct ByteBudget {
    cap: u64,
    used: Mutex<u64>,
    freed: Notify,
}

pub struct Reservation {
    budget: &'static ByteBudget,
    bytes: u64,
}

impl ByteBudget {
    pub const fn new(cap: u64) -> Self {
        Self {
            cap,
            used: Mutex::new(0),
            freed: Notify::const_new(),
        }
    }

    fn take(&'static self, bytes: u64) -> Option<Reservation> {
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        (*used + bytes <= self.cap).then(|| {
            *used += bytes;
            Reservation {
                budget: self,
                bytes,
            }
        })
    }

    fn give_back(&self, bytes: u64) {
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        *used = used.saturating_sub(bytes);
        drop(used);
        self.freed.notify_waiters();
    }

    pub fn try_reserve(&'static self, bytes: u64) -> Option<Reservation> {
        (bytes <= self.cap).then(|| self.take(bytes)).flatten()
    }

    pub async fn reserve(&'static self, bytes: u64) -> Option<Reservation> {
        if bytes > self.cap {
            return None;
        }
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            if let Some(reservation) = self.take(bytes) {
                return Some(reservation);
            }
            freed.await;
        }
    }
}

impl Reservation {
    pub fn absorb(&mut self, mut other: Reservation) {
        if std::ptr::eq(self.budget, other.budget) {
            self.bytes += std::mem::take(&mut other.bytes);
        }
    }

    pub fn shrink_to(&mut self, bytes: u64) {
        let freed = self.bytes.saturating_sub(bytes);
        self.bytes -= freed;
        if freed > 0 {
            self.budget.give_back(freed);
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.budget.give_back(self.bytes);
        }
    }
}

impl std::fmt::Debug for Reservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Reservation({} bytes)", self.bytes)
    }
}

pub struct DecodeBudget {
    running: Semaphore,
    small: Semaphore,
    memory: ByteBudget,
    transfer: ByteBudget,
}

pub struct DecodePermit {
    _memory: Reservation,
    _running: SemaphorePermit<'static>,
}

#[derive(Debug)]
pub struct ImageHold {
    transfer: Reservation,
    memory: Reservation,
}

pub struct TransferHold(Reservation);

impl ImageHold {
    pub fn add_memory(&mut self, more: Reservation) {
        self.memory.absorb(more);
    }

    pub fn hold_only(mut self, bytes: u64) -> ImageHold {
        self.memory.shrink_to(bytes);
        self
    }

    pub fn into_transfer(self) -> TransferHold {
        TransferHold(self.transfer)
    }

    pub fn keep(mut self, bytes: u64) -> ImageHold {
        self.memory.shrink_to(bytes);
        self.transfer.shrink_to(bytes);
        self
    }
}

impl DecodeBudget {
    pub const fn new(running: usize) -> Self {
        Self {
            running: Semaphore::const_new(running),
            small: Semaphore::const_new(SMALL_DECODE_LANES),
            memory: ByteBudget::new(DECODE_MEMORY),
            transfer: ByteBudget::new(TRANSFER_MEMORY_MB as u64 * MB),
        }
    }

    pub async fn acquire(&'static self, head: &Header) -> Option<DecodePermit> {
        let memory = self.memory.reserve(head.reservation()).await?;
        let running = self.running_for(head.peak).await?;
        Some(DecodePermit {
            _memory: memory,
            _running: running,
        })
    }

    pub async fn running_for(&'static self, peak: u64) -> Option<SemaphorePermit<'static>> {
        let lane = match peak <= SMALL_DECODE_BYTES {
            true => &self.small,
            false => &self.running,
        };
        lane.acquire().await.ok()
    }

    pub async fn hold(&'static self, bytes: u64) -> Option<ImageHold> {
        let transfer = self.transfer.reserve(bytes).await?;
        self.grow(TransferHold(transfer), bytes + METADATA_BYTES)
            .await
    }

    pub async fn header_read(&'static self) -> Option<Reservation> {
        self.memory.reserve(METADATA_BYTES).await
    }

    pub async fn grow(&'static self, transfer: TransferHold, bytes: u64) -> Option<ImageHold> {
        let memory = self.memory.reserve(bytes).await?;
        Some(ImageHold {
            transfer: transfer.0,
            memory,
        })
    }

    pub fn try_memory(&'static self, bytes: u64) -> Option<Reservation> {
        self.memory.try_reserve(bytes)
    }
}
