use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::metadata::Orientation;
use image::{
    DynamicImage, GrayImage, ImageDecoder, ImageEncoder, ImageReader, Limits, RgbImage, RgbaImage,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, SemaphorePermit};

pub const FULL_MAX_EDGE: u32 = 4096;
pub const FULL_MAX_PIXELS: u64 = 16_000_000;
pub const DECODE_MEMORY_MB: u32 = 192;
pub const TRANSFER_MEMORY_MB: u32 = 64;
const MB: u64 = 1 << 20;
const DCT_SCALES: [u32; 4] = [8, 4, 2, 1];
const WHOLE_JPEG_MAX_BYTES: u64 = (DECODE_MEMORY_MB as u64 / 2) * MB;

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
    Jpeg { dct: u32 },
    Other { decoded_bytes: u64 },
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

fn output_bytes((w, h): (u32, u32)) -> u64 {
    u64::from(w) * u64::from(h) * 4
}

impl Header {
    pub fn peak_bytes(&self) -> u64 {
        self.peak
    }

    pub fn permits(&self) -> u32 {
        self.peak.div_ceil(MB).max(1) as u32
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

struct JpegShape {
    raw: (u32, u32),
    target_raw: (u32, u32),
    progressive: bool,
    components: u64,
    turned: bool,
}

fn jpeg_peak(shape: &JpegShape, dct: u32) -> u64 {
    let decoded = (scaled(shape.raw.0, dct), scaled(shape.raw.1, dct));
    let target = (
        shape.target_raw.0.min(decoded.0),
        shape.target_raw.1.min(decoded.1),
    );
    let samples = u64::from(decoded.0) * u64::from(decoded.1);
    let coefficients = match shape.progressive {
        true => u64::from(shape.raw.0) * u64::from(shape.raw.1) * shape.components * 2,
        false => 0,
    };
    let planes = samples * shape.components;
    let pixels = samples * 3;
    let resized = match target == decoded {
        true => 0,
        false => u64::from(target.0) * u64::from(target.1) * 3,
    };
    let kept = if resized == 0 { pixels } else { resized };
    let rotation = if shape.turned { kept } else { 0 };
    (coefficients + planes + pixels)
        .max(pixels + resized)
        .max(kept + rotation)
        .max(kept + output_bytes(target))
        + MB
}

fn jpeg_header(bytes: &[u8], fit: ImageFit) -> Result<Header, ScaleError> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.read_info().map_err(|_| ScaleError::Undecodable)?;
    let info = decoder.info().ok_or(ScaleError::Undecodable)?;
    let raw = (u32::from(info.width), u32::from(info.height));
    let orientation = decoder
        .exif_data()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    let (width, height) = oriented(raw, orientation);
    let target = fit.fitted(width, height);
    let (rw, rh) = oriented(target, orientation);
    let progressive = info.coding_process == jpeg_decoder::CodingProcess::DctProgressive;
    let components = jpeg_components(info.pixel_format);
    let shape = JpegShape {
        raw,
        target_raw: (rw, rh),
        progressive,
        components,
        turned: turned(orientation),
    };
    let peak_at = |dct: u32| jpeg_peak(&shape, dct);
    let covering = DCT_SCALES
        .into_iter()
        .find(|dct| scaled(raw.0, *dct) >= rw && scaled(raw.1, *dct) >= rh)
        .unwrap_or(1);
    let budget = u64::from(DECODE_MEMORY_MB) * MB;
    let dct = DCT_SCALES
        .into_iter()
        .filter(|dct| *dct >= covering)
        .rev()
        .find(|dct| peak_at(*dct) <= budget)
        .ok_or(ScaleError::TooLarge)?;
    let decoded = oriented((scaled(raw.0, dct), scaled(raw.1, dct)), orientation);
    let target = (target.0.min(decoded.0), target.1.min(decoded.1));
    Ok(Header {
        width,
        height,
        raw,
        orientation,
        source: Source::Jpeg { dct },
        target,
        peak: peak_at(dct),
    })
}

fn reader(bytes: &[u8]) -> Result<ImageReader<Cursor<&[u8]>>, ScaleError> {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| ScaleError::Undecodable)
}

pub fn header(bytes: &[u8], fit: ImageFit) -> Result<Header, ScaleError> {
    let source = reader(bytes)?;
    let jpeg = source.format() == Some(image::ImageFormat::Jpeg);
    match (jpeg, whole_header(source, fit)) {
        (false, whole) => whole,
        (true, Ok(whole)) => {
            let whole = Header {
                peak: whole.peak + whole_jpeg_working(bytes)?,
                ..whole
            };
            match whole.peak <= WHOLE_JPEG_MAX_BYTES {
                true => Ok(whole),
                false => jpeg_header(bytes, fit),
            }
        }
        (true, Err(_)) => jpeg_header(bytes, fit),
    }
}

fn whole_jpeg_working(bytes: &[u8]) -> Result<u64, ScaleError> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.read_info().map_err(|_| ScaleError::Undecodable)?;
    let info = decoder.info().ok_or(ScaleError::Undecodable)?;
    let samples =
        u64::from(info.width) * u64::from(info.height) * jpeg_components(info.pixel_format);
    let coefficients = match info.coding_process == jpeg_decoder::CodingProcess::DctProgressive {
        true => samples * 2,
        false => 0,
    };
    Ok(coefficients + samples / 32)
}

fn jpeg_components(format: jpeg_decoder::PixelFormat) -> u64 {
    match format {
        jpeg_decoder::PixelFormat::L8 => 1,
        jpeg_decoder::PixelFormat::L16 => 2,
        jpeg_decoder::PixelFormat::RGB24 => 3,
        jpeg_decoder::PixelFormat::CMYK32 => 4,
    }
}

fn whole_header(source: ImageReader<Cursor<&[u8]>>, fit: ImageFit) -> Result<Header, ScaleError> {
    let mut decoder = source.into_decoder().map_err(|_| ScaleError::Undecodable)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let raw = decoder.dimensions();
    let (width, height) = oriented(raw, orientation);
    if width == 0 || height == 0 {
        return Err(ScaleError::Undecodable);
    }
    let decoded_bytes = decoder.total_bytes();
    let target = fit.fitted(width, height);
    let per_pixel = decoded_bytes.div_ceil(u64::from(raw.0) * u64::from(raw.1));
    let resized = match target == (width, height) {
        true => 0,
        false => u64::from(target.0) * u64::from(target.1) * per_pixel,
    };
    let kept = if resized == 0 { decoded_bytes } else { resized };
    let rotation = if turned(orientation) { kept } else { 0 };
    let peak = (decoded_bytes + resized)
        .max(kept + rotation)
        .max(kept + output_bytes(target))
        + MB;
    match peak > u64::from(DECODE_MEMORY_MB) * MB {
        true => Err(ScaleError::TooLarge),
        false => Ok(Header {
            width,
            height,
            raw,
            orientation,
            source: Source::Other { decoded_bytes },
            target,
            peak,
        }),
    }
}

fn jpeg_pixels(bytes: &[u8], head: &Header, dct: u32) -> Result<DynamicImage, ScaleError> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.read_info().map_err(|_| ScaleError::Undecodable)?;
    let want = (scaled(head.raw.0, dct), scaled(head.raw.1, dct));
    decoder
        .scale(want.0 as u16, want.1 as u16)
        .map_err(|_| ScaleError::Undecodable)?;
    let pixels = decoder.decode().map_err(|_| ScaleError::Undecodable)?;
    let info = decoder.info().ok_or(ScaleError::Undecodable)?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    let image = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => GrayImage::from_raw(w, h, pixels).map(DynamicImage::from),
        jpeg_decoder::PixelFormat::RGB24 => {
            RgbImage::from_raw(w, h, pixels).map(DynamicImage::from)
        }
        jpeg_decoder::PixelFormat::CMYK32 => RgbImage::from_raw(
            w,
            h,
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| {
                    let k = u32::from(p[3]);
                    [p[0], p[1], p[2]].map(|c| (u32::from(c) * k / 255) as u8)
                })
                .collect(),
        )
        .map(DynamicImage::from),
        jpeg_decoder::PixelFormat::L16 => GrayImage::from_raw(
            w,
            h,
            pixels.as_chunks::<2>().0.iter().map(|p| p[0]).collect(),
        )
        .map(DynamicImage::from),
    };
    image.ok_or(ScaleError::Undecodable)
}

fn other_pixels(
    bytes: &[u8],
    head: &Header,
    decoded_bytes: u64,
) -> Result<DynamicImage, ScaleError> {
    let mut limits = Limits::default();
    limits.max_alloc = Some(decoded_bytes + MB);
    let mut source = reader(bytes)?;
    source.limits(limits);
    let decoder = source.into_decoder().map_err(|_| ScaleError::Undecodable)?;
    let image = DynamicImage::from_decoder(decoder).map_err(|_| ScaleError::Undecodable)?;
    match (image.width(), image.height()) == head.raw {
        true => Ok(image),
        false => Err(ScaleError::Undecodable),
    }
}

pub fn scale(bytes: &[u8], head: &Header) -> Result<RgbaImage, ScaleError> {
    scale_image(bytes, head).map(DynamicImage::into_rgba8)
}

pub fn scale_image(bytes: &[u8], head: &Header) -> Result<DynamicImage, ScaleError> {
    let source = match head.source {
        Source::Jpeg { dct, .. } => jpeg_pixels(bytes, head, dct)?,
        Source::Other { decoded_bytes } => other_pixels(bytes, head, decoded_bytes)?,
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

pub struct DecodeBudget {
    running: Semaphore,
    memory: Semaphore,
    transfer: Semaphore,
}

pub struct DecodePermit<'a> {
    _running: SemaphorePermit<'a>,
    _memory: SemaphorePermit<'a>,
}

impl DecodeBudget {
    pub const fn new(running: usize) -> Self {
        Self {
            running: Semaphore::const_new(running),
            memory: Semaphore::const_new(DECODE_MEMORY_MB as usize),
            transfer: Semaphore::const_new(TRANSFER_MEMORY_MB as usize),
        }
    }

    pub async fn acquire(&self, head: &Header) -> Option<DecodePermit<'_>> {
        self.acquire_with(head, 0).await
    }

    pub async fn acquire_with(&self, head: &Header, extra: u64) -> Option<DecodePermit<'_>> {
        let permits = memory_permits(head.peak + extra)?;
        let running = self.running.acquire().await.ok()?;
        let memory = self.memory.acquire_many(permits).await.ok()?;
        Some(DecodePermit {
            _running: running,
            _memory: memory,
        })
    }
}

fn permits_within(bytes: u64, cap: u32) -> Option<u32> {
    u32::try_from(bytes.div_ceil(MB).max(1))
        .ok()
        .filter(|n| *n <= cap)
}

fn memory_permits(bytes: u64) -> Option<u32> {
    permits_within(bytes, DECODE_MEMORY_MB)
}

fn kept_permits(bytes: u64) -> usize {
    bytes.div_ceil(MB).max(1) as usize
}

pub struct ImageHold {
    transfer: SemaphorePermit<'static>,
    memory: SemaphorePermit<'static>,
}

pub struct TransferHold(SemaphorePermit<'static>);

impl std::fmt::Debug for ImageHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ImageHold(transfer {} MiB, memory {} MiB)",
            self.transfer.num_permits(),
            self.memory.num_permits()
        )
    }
}

impl ImageHold {
    pub fn add_memory(&mut self, more: SemaphorePermit<'static>) {
        self.memory.merge(more);
    }

    pub fn into_transfer(self) -> TransferHold {
        TransferHold(self.transfer)
    }

    pub fn keep(mut self, bytes: u64) -> ImageHold {
        let kept = kept_permits(bytes);
        drop(
            self.memory
                .split(self.memory.num_permits().saturating_sub(kept)),
        );
        drop(
            self.transfer
                .split(self.transfer.num_permits().saturating_sub(kept)),
        );
        self
    }
}

impl DecodeBudget {
    pub async fn hold(&'static self, bytes: u64) -> Option<ImageHold> {
        let transfer = self
            .transfer
            .acquire_many(permits_within(bytes, TRANSFER_MEMORY_MB)?)
            .await
            .ok()?;
        self.grow(TransferHold(transfer), bytes).await
    }

    pub async fn grow(&'static self, transfer: TransferHold, bytes: u64) -> Option<ImageHold> {
        let memory = self
            .memory
            .acquire_many(memory_permits(bytes)?)
            .await
            .ok()?;
        Some(ImageHold {
            transfer: transfer.0,
            memory,
        })
    }

    pub fn try_memory(&'static self, bytes: u64) -> Option<SemaphorePermit<'static>> {
        self.memory.try_acquire_many(memory_permits(bytes)?).ok()
    }

    pub async fn running(&self) -> Option<SemaphorePermit<'_>> {
        self.running.acquire().await.ok()
    }
}
