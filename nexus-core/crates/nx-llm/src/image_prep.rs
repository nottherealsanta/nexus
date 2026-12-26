//! Provider images (`llmhub/image_prep.py` and `llmhub/anthropic_images.py`): compression and resize
//! policy for screenshots, and Claude's own limits.
//!
//! The original artifact is never changed. Wire results are deterministic and cached so replay keeps a
//! stable prefix. Encoded bytes differ from Pillow's; dimensions, format choice and limits do not.

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use nx_types::ProviderError;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const WIRE_LONG_EDGE: u32 = 2000;
/// Leaves room for the data URL prefix within 1 MB.
pub const WIRE_MAX_BASE64_BYTES: usize = 999_900;
const PNG_PASSTHROUGH_MAX_BASE64_BYTES: usize = 384 * 1024;
const SMALL_PNG_MAX_PIXELS: u64 = 256 * 256;
const QUALITIES: [u8; 4] = [80, 70, 55, 40];
pub const IMAGE_BASE64_LIMIT: usize = 10_000_000;
pub const IMAGE_DIMENSION_LIMIT: u32 = 8000;
pub const MANY_IMAGE_DIMENSION_LIMIT: u32 = 3000;
/// Pillow's `MAX_IMAGE_PIXELS`, above which it warns of a decompression bomb.
const MAX_PIXELS: u64 = 89_478_485;
const CACHE_BYTE_LIMIT: usize = 32 * 1024 * 1024;

struct Cache {
    entries: VecDeque<(([u8; 32], u32), String)>,
    bytes: usize,
}

impl Cache {
    const fn new() -> Self {
        Self { entries: VecDeque::new(), bytes: 0 }
    }

    fn get(&mut self, key: &([u8; 32], u32)) -> Option<String> {
        let at = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(at)?;
        let value = entry.1.clone();
        self.entries.push_back(entry);
        Some(value)
    }

    fn put(&mut self, key: ([u8; 32], u32), value: &str) {
        if value.len() > CACHE_BYTE_LIMIT || self.entries.iter().any(|(k, _)| *k == key) {
            return;
        }
        while self.bytes + value.len() > CACHE_BYTE_LIMIT {
            let Some((_, removed)) = self.entries.pop_front() else { break };
            self.bytes -= removed.len();
        }
        self.bytes += value.len();
        self.entries.push_back((key, value.into()));
    }
}

static WIRE_CACHE: Mutex<Cache> = Mutex::new(Cache::new());
static CLAUDE_CACHE: Mutex<Cache> = Mutex::new(Cache::new());

fn cached(cache: &Mutex<Cache>, key: &([u8; 32], u32)) -> Option<String> {
    cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(key)
}

fn remember(cache: &Mutex<Cache>, key: ([u8; 32], u32), value: &str) {
    cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).put(key, value);
}

/// `prepare_wire_image` of an optional data URL, as the JSON the body carries.
pub fn wire_url(url: Option<&str>) -> Value {
    url.map_or(Value::Null, |u| prepare_wire_image(u).into())
}

/// `data:<mime>;base64,<data>` of a supported type: `(mime, data)`.
fn split_data_url(url: &str) -> Option<(&str, &str)> {
    let (header, data) = url.split_once(',')?;
    let mime = header.strip_prefix("data:")?.strip_suffix(";base64")?;
    mime.starts_with("image/").then_some((mime, data))
}

fn format_of(mime: &str) -> Option<ImageFormat> {
    match mime {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::WebP),
        _ => None,
    }
}

struct Source {
    raw: Vec<u8>,
    format: ImageFormat,
    width: u32,
    height: u32,
}

/// The header of an image; `None` when it cannot be read safely.
fn open(data: &str) -> Option<Source> {
    let raw = STANDARD.decode(data).ok()?;
    let format = image::guess_format(&raw).ok()?;
    let (width, height) = ImageReader::with_format(Cursor::new(&raw), format).into_dimensions().ok()?;
    (u64::from(width) * u64::from(height) <= MAX_PIXELS).then_some(Source { raw, format, width, height })
}

/// Decoded and turned upright (`ImageOps.exif_transpose`).
fn decode(source: &Source) -> Option<DynamicImage> {
    let mut decoder = ImageReader::with_format(Cursor::new(&source.raw), source.format).into_decoder().ok()?;
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Some(image)
}

fn png(image: &DynamicImage, compression: CompressionType) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    image.write_with_encoder(PngEncoder::new_with_quality(&mut out, compression, PngFilter::Adaptive)).ok()?;
    Some(out)
}

fn jpeg(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let rgb = DynamicImage::ImageRgb8(image.to_rgb8());
    rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut out, quality)).ok()?;
    Some(out)
}

fn base64_length(raw: &[u8]) -> usize {
    raw.len().div_ceil(3) * 4
}

fn data_url(mime: &str, raw: &[u8]) -> String {
    format!("data:{mime};base64,{}", STANDARD.encode(raw))
}

fn has_transparency(image: &DynamicImage) -> bool {
    if !image.color().has_alpha() {
        return false;
    }
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let (columns, rows) = (width.min(64), height.min(64));
    let at = |i: u32, size: u32, count: u32| (f64::from(i) + 0.5) * f64::from(size) / f64::from(count);
    let transparent = (0..rows)
        .flat_map(|row| (0..columns).map(move |column| (column, row)))
        .filter(|&(column, row)| {
            rgba.get_pixel(at(column, width, columns) as u32, at(row, height, rows) as u32).0[3] < 250
        })
        .count();
    transparent as f64 > f64::from(columns * rows) * 0.05
}

/// Compress screenshots and resize oversized data URLs; undecodable inputs are left for the provider to
/// reject.
pub fn prepare_wire_image(url: &str) -> String {
    let Some((mime, data)) = split_data_url(url) else { return url.into() };
    let Some(format) = format_of(mime) else { return url.into() };
    let key = (Sha256::digest(url.as_bytes()).into(), WIRE_LONG_EDGE);
    if let Some(found) = cached(&WIRE_CACHE, &key) {
        return found;
    }
    match shrink(mime, format, data) {
        Some(result) => {
            remember(&WIRE_CACHE, key, &result);
            result
        }
        None => url.into(),
    }
}

/// The replacement for a wire image, or `None` to keep it.
fn shrink(mime: &str, format: ImageFormat, data: &str) -> Option<String> {
    let source = open(data).filter(|s| s.format == format)?;
    let fits = source.width.max(source.height) <= WIRE_LONG_EDGE && data.len() <= WIRE_MAX_BASE64_BYTES;
    let small_png = data.len() <= PNG_PASSTHROUGH_MAX_BASE64_BYTES
        || u64::from(source.width) * u64::from(source.height) <= SMALL_PNG_MAX_PIXELS;
    if fits && (mime != "image/png" || small_png) {
        return None;
    }
    let image = decode(&source)?;
    let transparent = mime != "image/jpeg" && has_transparency(&image);
    if fits {
        if transparent {
            return None;
        }
        let encoded = jpeg(&image, QUALITIES[0])?;
        return (base64_length(&encoded) < data.len()).then(|| data_url("image/jpeg", &encoded));
    }
    let (width, height) = (image.width(), image.height());
    let edge = f64::from(WIRE_LONG_EDGE);
    let scale = (edge / f64::from(width)).min(edge / f64::from(height)).min(1.0);
    let scaled = |side: u32| ((f64::from(side) * scale + 0.5) as u32).max(1);
    let mut size = (scaled(width), scaled(height));
    for _ in 0..32 {
        let resized;
        let current = if size == (width, height) {
            &image
        } else {
            resized = resize(&image, size.0, size.1);
            &resized
        };
        let png_first = transparent || u64::from(size.0) * u64::from(size.1) <= SMALL_PNG_MAX_PIXELS;
        let mut encoders: Vec<Option<u8>> = QUALITIES.iter().map(|&q| Some(q)).collect();
        encoders.insert(if png_first { 0 } else { encoders.len() }, None);
        for quality in encoders {
            let (kind, encoded) = match quality {
                Some(quality) => ("image/jpeg", jpeg(current, quality)?),
                None => ("image/png", png(&eight_bit(current), CompressionType::Best)?),
            };
            if base64_length(&encoded) <= WIRE_MAX_BASE64_BYTES {
                return Some(data_url(kind, &encoded));
            }
        }
        let next = |side: u32| ((f64::from(side) * 0.75) as u32).max(1);
        let smaller = (next(size.0), next(size.1));
        if smaller == size {
            break;
        }
        size = smaller;
    }
    None
}

fn eight_bit(image: &DynamicImage) -> DynamicImage {
    if image.color().has_alpha() {
        DynamicImage::ImageRgba8(image.to_rgba8())
    } else {
        DynamicImage::ImageRgb8(image.to_rgb8())
    }
}

/// Lanczos, with colors premultiplied by alpha as Pillow resizes them, so the color of a transparent pixel
/// does not bleed into its neighbours. The arithmetic is Pillow's.
fn resize(image: &DynamicImage, width: u32, height: u32) -> DynamicImage {
    if !image.color().has_alpha() {
        return image.resize_exact(width, height, FilterType::Lanczos3);
    }
    let mut source = image.to_rgba8();
    for pixel in source.pixels_mut() {
        let alpha = u32::from(pixel.0[3]);
        for color in &mut pixel.0[..3] {
            let product = u32::from(*color) * alpha + 128;
            *color = (((product >> 8) + product) >> 8) as u8;
        }
    }
    let mut out = image::imageops::resize(&source, width, height, FilterType::Lanczos3);
    for pixel in out.pixels_mut() {
        let alpha = u32::from(pixel.0[3]);
        if alpha != 0 && alpha != 255 {
            for color in &mut pixel.0[..3] {
                *color = (u32::from(*color) * 255 / alpha).min(255) as u8;
            }
        }
    }
    DynamicImage::ImageRgba8(out)
}

/// Pillow's `Image.thumbnail` size for a square box.
pub fn thumbnail_size(width: u32, height: u32, limit: u32) -> (u32, u32) {
    if width <= limit && height <= limit {
        return (width, height);
    }
    let aspect = f64::from(width) / f64::from(height);
    let side = f64::from(limit);
    let pick = |number: f64, key: &dyn Fn(f64) -> f64| {
        let (low, high) = (number.floor(), number.ceil());
        (if key(high) < key(low) { high } else { low }).max(1.0) as u32
    };
    if 1.0 >= aspect {
        (pick(side * aspect, &|n| (aspect - n / side).abs()), limit)
    } else {
        (limit, pick(side / aspect, &|n| if n == 0.0 { 0.0 } else { (aspect - side / n).abs() }))
    }
}

/// `(media type, base64)` within Claude's per-image limits.
pub fn prepare_claude_image(url: &str, dimension_limit: u32) -> Result<(String, String), ProviderError> {
    let key = (Sha256::digest(url.as_bytes()).into(), dimension_limit);
    if let Some(found) = cached(&CLAUDE_CACHE, &key)
        && let Some((mime, data)) = found.split_once(',')
    {
        return Ok((mime.into(), data.into()));
    }
    let (mime, data) =
        split_data_url(url).ok_or_else(|| ProviderError::new("claude: images must be base64 data URLs"))?;
    let format = format_of(mime)
        .ok_or_else(|| ProviderError::new("claude: images must be PNG, JPEG, GIF or WebP"))?;
    let unsafe_image = || ProviderError::new("claude: image cannot be decoded safely");
    let source = open(data).ok_or_else(unsafe_image)?;
    if source.format != format {
        return Err(ProviderError::new("claude: image format does not match its media type"));
    }
    if data.len() <= IMAGE_BASE64_LIMIT && source.width.max(source.height) <= dimension_limit {
        return Ok((mime.into(), data.into()));
    }
    let image = decode(&source).ok_or_else(unsafe_image)?;
    let is_jpeg = mime == "image/jpeg";
    let (width, height) = thumbnail_size(image.width(), image.height(), dimension_limit);
    let image = if (width, height) == (image.width(), image.height()) {
        image
    } else {
        resize(&image, width, height)
    };
    let mut image = if is_jpeg {
        DynamicImage::ImageRgb8(image.to_rgb8())
    } else {
        DynamicImage::ImageRgba8(image.to_rgba8())
    };
    let kind = if is_jpeg { "image/jpeg" } else { "image/png" };
    loop {
        let bytes = if is_jpeg { jpeg(&image, 95) } else { png(&image, CompressionType::Default) };
        let encoded = STANDARD.encode(bytes.ok_or_else(unsafe_image)?);
        if encoded.len() <= IMAGE_BASE64_LIMIT {
            remember(&CLAUDE_CACHE, key, &format!("{kind},{encoded}"));
            return Ok((kind.into(), encoded));
        }
        if image.width() == 1 && image.height() == 1 {
            return Err(ProviderError::new("claude: image cannot fit the per-image size limit"));
        }
        let scale = ((IMAGE_BASE64_LIMIT as f64 / encoded.len() as f64).sqrt() * 0.95).min(0.85);
        let shrunk = |side: u32| ((f64::from(side) * scale) as u32).max(1);
        image = resize(&image, shrunk(image.width()), shrunk(image.height()));
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// A PNG of zero pixels, one bit each, whose header declares these dimensions.
    fn bomb(width: u32, height: u32, rows: u32) -> String {
        let chunk = |kind: &[u8], data: &[u8]| {
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(data);
            let length = (data.len() as u32).to_be_bytes();
            [&length[..], kind, data, &crc.sum().to_be_bytes()].concat()
        };
        let mut pixels = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        let row = vec![0u8; width.div_ceil(8) as usize + 1];
        for _ in 0..rows {
            pixels.write_all(&row).unwrap();
        }
        let header = [&width.to_be_bytes()[..], &height.to_be_bytes(), &[1, 0, 0, 0, 0]].concat();
        let png = [
            b"\x89PNG\r\n\x1a\n".to_vec(),
            chunk(b"IHDR", &header),
            chunk(b"IDAT", &pixels.finish().unwrap()),
            chunk(b"IEND", b""),
        ]
        .concat();
        data_url("image/png", &png)
    }

    #[test]
    fn decompression_bombs_are_refused_from_their_header() {
        // One is a complete image just over Pillow's pixel limit, one only claims 40 gigapixels.
        for url in [bomb(10_000, 9_000, 9_000), bomb(200_000, 200_000, 1)] {
            assert!(open(url.split_once(',').unwrap().1).is_none());
            assert_eq!(prepare_wire_image(&url), url);
            let refused = prepare_claude_image(&url, IMAGE_DIMENSION_LIMIT).unwrap_err();
            assert_eq!(refused.message, "claude: image cannot be decoded safely");
        }
        assert!(open(bomb(9_000, 9_900, 1).split_once(',').unwrap().1).is_some());
    }

    #[test]
    fn the_cache_is_byte_bounded_and_drops_the_least_recently_used() {
        let mut cache = Cache::new();
        let value = "x".repeat(CACHE_BYTE_LIMIT / 3);
        let key = |n| ([n; 32], 0);
        for n in 1..=3 {
            cache.put(key(n), &value);
        }
        assert!(cache.get(&key(1)).is_some());
        cache.put(key(4), &value);
        assert_eq!([1, 2, 3, 4].map(|n| cache.get(&key(n)).is_some()), [true, false, true, true]);
        cache.put(key(5), &"x".repeat(CACHE_BYTE_LIMIT + 1));
        assert!(cache.get(&key(5)).is_none() && cache.bytes <= CACHE_BYTE_LIMIT);
    }

    #[test]
    fn transparent_colors_do_not_bleed_into_a_resized_image() {
        // Fully transparent red beside opaque blue.
        let source = image::RgbaImage::from_fn(2500, 20, |x, _| {
            image::Rgba(if x < 1250 { [255, 0, 0, 0] } else { [0, 0, 255, 255] })
        });
        let raw = png(&DynamicImage::ImageRgba8(source), CompressionType::Default).unwrap();
        let out = prepare_wire_image(&data_url("image/png", &raw));
        let bytes = STANDARD.decode(out.strip_prefix("data:image/png;base64,").unwrap()).unwrap();
        let resized = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(resized.dimensions(), (2000, 16));
        let edge: Vec<_> = (990..1010).map(|x| resized.get_pixel(x, 8).0).filter(|p| p[3] > 0).collect();
        assert!(edge.iter().any(|p| p[3] < 255));
        assert!(edge.iter().all(|p| p[0] == 0 && p[2] >= 254), "{edge:?}");
    }
}
