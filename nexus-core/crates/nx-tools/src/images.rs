//! Validate inline image attachments before accepting a turn.

use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use nx_types::Image;
use serde_json::Value;

use crate::py;

pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_IMAGES: usize = 8;

/// The error is Python's `ValueError` message.
pub fn image_parts(images: &Value) -> Result<Vec<Image>, String> {
    if images.is_null() {
        return Ok(Vec::new());
    }
    let images = images
        .as_array()
        .filter(|i| i.len() <= MAX_IMAGES)
        .ok_or("images must be a list of at most eight images")?;
    // `b64decode(validate=True)` accepts loose trailing bits.
    let config = GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical);
    let engine = GeneralPurpose::new(&base64::alphabet::STANDARD, config);
    let mut parts = Vec::new();
    let mut total = 0;
    for item in images {
        let item = item.as_object().ok_or("each image must have a name and data_url")?;
        let url = item
            .get("data_url")
            .and_then(Value::as_str)
            .filter(|u| py::len(u) <= MAX_IMAGE_BYTES * 4 / 3 + 128)
            .ok_or("image exceeds 8 MiB or has no data_url")?;
        let name = match item.get("name") {
            None => Some("image.png"),
            Some(v) => v.as_str(),
        };
        let name = name
            .filter(|n| !nx_base::compat::py_strip(n).is_empty() && py::len(n) <= 255)
            .ok_or("image name must be 1–255 characters")?;
        let unsupported = "images must be base64 PNG, JPEG, GIF or WebP data URLs";
        let (header, encoded) = url.split_once(',').ok_or(unsupported)?;
        let mime = header.strip_prefix("data:").unwrap_or(header);
        let mime = mime.strip_suffix(";base64").unwrap_or(mime);
        let prefix: &[u8] = match mime {
            "image/png" => b"\x89PNG\r\n\x1a\n",
            "image/jpeg" => b"\xff\xd8\xff",
            "image/gif" => b"GIF",
            "image/webp" => b"RIFF",
            _ => return Err(unsupported.into()),
        };
        if header != format!("data:{mime};base64") {
            return Err(unsupported.into());
        }
        let raw = engine.decode(encoded).map_err(|_| "invalid image base64")?;
        if raw.is_empty() || raw.len() > MAX_IMAGE_BYTES {
            return Err("image is empty or exceeds 8 MiB".into());
        }
        if !raw.starts_with(prefix) || (mime == "image/webp" && raw.get(8..12) != Some(b"WEBP")) {
            return Err("image bytes do not match its media type".into());
        }
        total += raw.len();
        if total > MAX_IMAGE_BYTES {
            return Err("images exceed 8 MiB in total".into());
        }
        parts.push(Image { data_url: Some(url.to_owned()), name: name.to_owned(), ..Image::default() });
    }
    Ok(parts)
}
