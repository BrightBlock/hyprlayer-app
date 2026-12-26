use std::collections::VecDeque;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, PoisonError};

use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, GrayAlphaImage, GrayImage, RgbImage, RgbaImage};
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
const DECODE_MEMORY: u64 = DECODE_MEMORY_MB as u64 * MB;
const METADATA_BYTES: u64 = 8 * MB;
const SMALL_DECODE_BYTES: u64 = 16 * MB;
const SMALL_DECODE_LANES: usize = 2;
const PNG_CHUNK: usize = 256 << 10;
const ENCODER_WORKING: u64 = 4 * MB;
const MAX_PIXEL_BYTES: u64 = 4;
const MAX_JPEG_COMPONENTS: u64 = 4;
const MAX_JPEG_EDGE: u64 = u16::MAX as u64;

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
    Jpeg { decoded_bytes: u64 },
    Png { decoded_bytes: u64 },
    Gif { canvas: bool },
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

const fn reservation(held: u64, peak: u64) -> u64 {
    held + peak
}

const fn header_read_bytes(source: u64) -> u64 {
    METADATA_BYTES + source
}

const fn worst_reservation(pixels: u64, held: u64, target_pixels: u64) -> u64 {
    let edges = 2 * MAX_JPEG_EDGE;
    let decoded_bytes = MAX_PIXEL_BYTES * pixels;
    let coefficients = 2 * MAX_JPEG_COMPONENTS * (pixels + 31 * edges + 31 * 31);
    let padded = MAX_JPEG_COMPONENTS * (pixels + 15 * edges + 15 * 15) / 16;
    let mcu_rows = (MAX_JPEG_EDGE + 1) * 64 * MAX_JPEG_COMPONENTS;
    let working = coefficients + padded + mcu_rows + header_read_bytes(held);
    let resized = MAX_PIXEL_BYTES * target_pixels;
    reservation(held, decoded_bytes + working + resized + MB)
}

pub const fn pixels_always_within_budget(held: u64, target_pixels: u64) -> u64 {
    let (mut fits, mut over) = (0, MAX_SOURCE_PIXELS + 1);
    while over - fits > 1 {
        let mid = fits + (over - fits) / 2;
        match worst_reservation(mid, held, target_pixels) <= DECODE_MEMORY {
            true => fits = mid,
            false => over = mid,
        }
    }
    fits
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

    pub fn answer_bytes(&self, lossy: bool) -> u64 {
        match lossy {
            true => jpeg_bound(self.target),
            false => png_bound(self.target),
        }
    }

    pub fn encoding(self, lossy: bool) -> Result<Header, ScaleError> {
        let pixels = area(self.target);
        let encode = match lossy {
            true => output_bytes(self.target) + pixels * 3 + jpeg_bound(self.target),
            false => output_bytes(self.target) + png_bound(self.target),
        } + ENCODER_WORKING;
        let peak = self.peak.max(encode);
        match within_budget(self.held, peak) {
            true => Ok(Header { peak, ..self }),
            false => Err(ScaleError::TooLarge),
        }
    }
}

fn png_bound((w, h): (u32, u32)) -> u64 {
    let data = (u64::from(w) * 4 + 1) * u64::from(h);
    data + data.div_ceil(4096) * 5 + data.div_ceil(PNG_CHUNK as u64) * 12 + 4096
}

fn jpeg_bound(size: (u32, u32)) -> u64 {
    area(size) * 3 + 64 * 1024
}

struct Bounded(Vec<u8>);

impl Bounded {
    fn with_bound(bound: u64) -> Result<Self, ScaleError> {
        usize::try_from(bound)
            .map(|bound| Self(Vec::with_capacity(bound)))
            .map_err(|_| ScaleError::TooLarge)
    }

    fn into_answer(self) -> Vec<u8> {
        let mut answer = self.0;
        answer.shrink_to_fit();
        answer
    }
}

impl std::io::Write for Bounded {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self.0.len() + buf.len() <= self.0.capacity() {
            true => {
                self.0.extend_from_slice(buf);
                Ok(buf.len())
            }
            false => Err(std::io::ErrorKind::WriteZero.into()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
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
        Some(ImageFormat::Webp) | None => Err(ScaleError::Undecodable),
    })
}

pub fn dimensions(bytes: &[u8]) -> Result<(u32, u32), ScaleError> {
    guarded(|| {
        let shape = match ImageFormat::sniff(bytes) {
            Some(ImageFormat::Png) => png_shape(bytes, ImageFit::FULL)?.0,
            Some(ImageFormat::Jpeg) => return jpeg_dimensions(bytes).and_then(within_source_limit),
            Some(ImageFormat::Gif) => gif_shape(bytes, ImageFit::FULL)?.0,
            Some(ImageFormat::Webp) | None => return Err(ScaleError::Undecodable),
        };
        within_source_limit(shape.size())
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
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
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

fn padded((w, h): (u32, u32)) -> u64 {
    u64::from(w.next_multiple_of(16)) * u64::from(h.next_multiple_of(16))
}

const MAX_SAMPLING: u64 = 4;
const COEFFICIENT_BLOCK_BYTES: u64 = 64 * 2;

fn coefficient_bytes(bytes: &[u8], shape: &Shape, info: &JpegInfo) -> u64 {
    let worst = || {
        let (w, h) = shape.raw;
        let side = 8 * MAX_SAMPLING as u32;
        u64::from(w.next_multiple_of(side))
            * u64::from(h.next_multiple_of(side))
            * info.components
            * 2
    };
    match info.progressive {
        true => frame_blocks(bytes, shape.raw, info.components)
            .map(|blocks| blocks * COEFFICIENT_BLOCK_BYTES)
            .unwrap_or_else(worst),
        false => 0,
    }
}

// WHY: zune allocates each component's coefficients at its own sampling but does not expose it,
// so this takes the largest count over every frame header in the bytes that matches zune's frame.
fn frame_blocks(bytes: &[u8], (w, h): (u32, u32), components: u64) -> Option<u64> {
    bytes
        .windows(2)
        .enumerate()
        .filter(|(_, m)| {
            m[0] == 0xFF && matches!(m[1], 0xC0..=0xCF) && !matches!(m[1], 0xC4 | 0xC8 | 0xCC)
        })
        .filter_map(|(at, _)| bytes.get(at + 4..))
        .filter_map(|frame| frame_sampling(frame, (w, h), components))
        .map(|(h_max, v_max, units)| {
            u64::from(w).div_ceil(8 * h_max) * u64::from(h).div_ceil(8 * v_max) * units
        })
        .max()
}

fn frame_sampling(frame: &[u8], (w, h): (u32, u32), components: u64) -> Option<(u64, u64, u64)> {
    let height = u32::from(u16::from_be_bytes([*frame.get(1)?, *frame.get(2)?]));
    let width = u32::from(u16::from_be_bytes([*frame.get(3)?, *frame.get(4)?]));
    let count = u64::from(*frame.get(5)?);
    let factors: Vec<(u64, u64)> = frame
        .get(6..6 + 3 * count as usize)?
        .as_chunks::<3>()
        .0
        .iter()
        .map(|c| {
            (
                u64::from(c[1] >> 4).clamp(1, MAX_SAMPLING),
                u64::from(c[1] & 0x0F).clamp(1, MAX_SAMPLING),
            )
        })
        .collect();
    ((width, height, count) == (w, h, components)).then(|| {
        let h_max = factors.iter().map(|f| f.0).max().unwrap_or(1);
        let v_max = factors.iter().map(|f| f.1).max().unwrap_or(1);
        (h_max, v_max, factors.iter().map(|(a, b)| a * b).sum())
    })
}

fn jpeg_header(bytes: &[u8], fit: ImageFit, held: u64) -> Result<Header, ScaleError> {
    let (shape, info, decoded_bytes) = zune_shape(bytes, fit)?;
    within_source_limit(shape.raw)?;
    let mcu_rows = u64::from(shape.raw.0.next_multiple_of(16)) * 64 * info.components;
    let working = coefficient_bytes(bytes, &shape, &info)
        + padded(shape.raw) * info.components / 16
        + mcu_rows
        + header_read_bytes(bytes.len() as u64);
    let peak = shape.whole_peak(decoded_bytes, working);
    shape.header(Source::Jpeg { decoded_bytes }, peak, held)
}

fn jpeg_dimensions(bytes: &[u8]) -> Result<(u32, u32), ScaleError> {
    zune_shape(bytes, ImageFit::FULL).map(|(shape, _, _)| shape.size())
}

fn jpeg_pixels(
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

pub fn scale(bytes: &[u8], head: &Header) -> Result<RgbaImage, ScaleError> {
    scale_image(bytes, head).map(DynamicImage::into_rgba8)
}

pub fn scale_image(bytes: &[u8], head: &Header) -> Result<DynamicImage, ScaleError> {
    guarded(|| {
        let source = match head.source {
            Source::Jpeg { decoded_bytes } => jpeg_pixels(bytes, head, decoded_bytes)?,
            Source::Png { decoded_bytes } => png_pixels(bytes, decoded_bytes)?,
            Source::Gif { canvas } => gif_pixels(bytes, head, canvas)?,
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

pub fn encode_jpeg(image: DynamicImage, quality: u8) -> Result<Vec<u8>, ScaleError> {
    let mut out = Bounded::with_bound(jpeg_bound((image.width(), image.height())))?;
    let encoder = JpegEncoder::new_with_quality(&mut out, quality);
    let written = match &image {
        DynamicImage::ImageLuma8(gray) => gray.write_with_encoder(encoder),
        DynamicImage::ImageRgb8(rgb) => rgb.write_with_encoder(encoder),
        other => other.to_rgb8().write_with_encoder(encoder),
    };
    drop(image);
    written.map_err(|_| ScaleError::TooLarge)?;
    Ok(out.into_answer())
}

fn png_with(image: &RgbaImage, compression: png::Compression) -> Result<Bounded, ScaleError> {
    let mut out = Bounded::with_bound(png_bound(image.dimensions()))?;
    let failed = |_| ScaleError::TooLarge;
    let mut encoder = png::Encoder::new(&mut out, image.width(), image.height());
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(compression);
    encoder.set_filter(png::Filter::Adaptive);
    let mut writer = encoder.write_header().map_err(failed)?;
    let mut stream = writer.stream_writer_with_size(PNG_CHUNK).map_err(failed)?;
    std::io::Write::write_all(&mut stream, image.as_raw()).map_err(|_| ScaleError::TooLarge)?;
    stream.finish().map_err(failed)?;
    writer.finish().map_err(failed)?;
    Ok(out)
}

pub fn encode_png(image: RgbaImage) -> Result<Vec<u8>, ScaleError> {
    let out = png_with(&image, png::Compression::Fast)
        .or_else(|_| png_with(&image, png::Compression::NoCompression));
    drop(image);
    out.map(Bounded::into_answer)
}

pub struct ByteBudget {
    cap: u64,
    ledger: Mutex<Ledger>,
    freed: Notify,
}

struct Ledger {
    used: u64,
    waiting: VecDeque<(u64, u64)>,
    next_ticket: u64,
}

impl Ledger {
    fn admits(&self, cap: u64, ticket: Option<u64>, bytes: u64) -> bool {
        let ahead = match self.waiting.front() {
            Some(&(first, _)) if Some(first) == ticket => 0,
            Some(&(_, need)) => need,
            None => 0,
        };
        self.used + bytes + ahead <= cap
    }
}

pub struct Reservation {
    budget: &'static ByteBudget,
    bytes: u64,
}

struct Waiting {
    budget: &'static ByteBudget,
    ticket: u64,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.budget.leave(self.ticket);
    }
}

impl ByteBudget {
    pub const fn new(cap: u64) -> Self {
        Self {
            cap,
            ledger: Mutex::new(Ledger {
                used: 0,
                waiting: VecDeque::new(),
                next_ticket: 0,
            }),
            freed: Notify::const_new(),
        }
    }

    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn give_back(&self, bytes: u64) {
        let mut ledger = self.ledger();
        ledger.used = ledger.used.saturating_sub(bytes);
        drop(ledger);
        self.freed.notify_waiters();
    }

    fn leave(&self, ticket: u64) {
        let mut ledger = self.ledger();
        let was_first = ledger
            .waiting
            .front()
            .is_some_and(|&(first, _)| first == ticket);
        ledger.waiting.retain(|&(t, _)| t != ticket);
        drop(ledger);
        if was_first {
            self.freed.notify_waiters();
        }
    }

    fn grant(&'static self, ledger: &mut Ledger, bytes: u64) -> Reservation {
        ledger.used += bytes;
        Reservation {
            budget: self,
            bytes,
        }
    }

    pub fn try_reserve(&'static self, bytes: u64) -> Option<Reservation> {
        let mut ledger = self.ledger();
        (bytes <= self.cap && ledger.admits(self.cap, None, bytes))
            .then(|| self.grant(&mut ledger, bytes))
    }

    pub async fn reserve(&'static self, bytes: u64) -> Option<Reservation> {
        if bytes > self.cap {
            return None;
        }
        let ticket = {
            let mut ledger = self.ledger();
            if ledger.admits(self.cap, None, bytes) {
                return Some(self.grant(&mut ledger, bytes));
            }
            let ticket = ledger.next_ticket;
            ledger.next_ticket += 1;
            ledger.waiting.push_back((ticket, bytes));
            ticket
        };
        let waiting = Waiting {
            budget: self,
            ticket,
        };
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            {
                let mut ledger = self.ledger();
                if ledger.admits(self.cap, Some(ticket), bytes) {
                    let reservation = self.grant(&mut ledger, bytes);
                    drop(ledger);
                    drop(waiting);
                    return Some(reservation);
                }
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

impl ImageHold {
    pub fn add_memory(&mut self, more: Reservation) {
        self.memory.absorb(more);
    }

    pub fn hold_only(mut self, bytes: u64) -> ImageHold {
        self.memory.shrink_to(bytes);
        self
    }

    pub fn add_transfer(&mut self, more: Reservation) {
        self.transfer.absorb(more);
    }

    pub fn transfer_bytes(&self) -> u64 {
        self.transfer.bytes
    }

    pub fn hold_source(mut self, bytes: u64) -> ImageHold {
        self.memory.shrink_to(bytes + header_read_bytes(bytes));
        self.transfer.shrink_to(bytes);
        self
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
        self.hold_answer(bytes, bytes + header_read_bytes(bytes))
            .await
    }

    pub async fn header_read(&'static self, bytes: u64) -> Option<Reservation> {
        self.memory.reserve(header_read_bytes(bytes)).await
    }

    pub async fn hold_answer(&'static self, transfer: u64, memory: u64) -> Option<ImageHold> {
        let transfer = self.transfer.reserve(transfer).await?;
        let memory = self.memory.reserve(memory).await?;
        Some(ImageHold { transfer, memory })
    }

    pub fn try_memory(&'static self, bytes: u64) -> Option<Reservation> {
        self.memory.try_reserve(bytes)
    }

    pub fn try_transfer(&'static self, bytes: u64) -> Option<Reservation> {
        self.transfer.try_reserve(bytes)
    }
}
