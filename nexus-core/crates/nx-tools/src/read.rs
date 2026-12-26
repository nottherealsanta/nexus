//! `read`: a text file with line numbers, by line window, after a `[version abcdef]` line.
//!
//! Lines over 2,000 characters and output over 30,000 characters are clipped, and the output says so.

use std::io::Cursor;
use std::path::Path;

use image::ImageDecoder;
use nx_types::{MAX_OUTPUT_CHARS, Media, ToolContext, ToolError, ToolOutput, arguments, resolve};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{blocking, display, io_error, py, suggest};

pub const DEFAULT_LIMIT: i64 = 2000;
pub const MAX_LINE_CHARS: usize = 2000;

/// SHA-256 as lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// The first 6 hex digits of SHA-256 over the whole file; computed, never stored.
pub fn file_version(data: &[u8]) -> String {
    sha256_hex(data)[..6].to_owned()
}

fn image_mime(data: &[u8]) -> Option<&'static str> {
    let signatures: [(&[u8], &str); 4] = [
        (b"\x89PNG\r\n\x1a\n", "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
    ];
    if let Some((_, mime)) = signatures.iter().find(|(s, _)| data.starts_with(s)) {
        return Some(mime);
    }
    (data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP")).then_some("image/webp")
}

/// `int(value)` for offset and limit; `None`, zero and `""` are not special beyond Python's rules.
fn integer(value: Option<&Value>, default: i64) -> Result<i64, ToolError> {
    let bad = || ToolError::new("offset and limit must be integers");
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(n)) => {
            if let Some(v) = n.as_i64() {
                Ok(if v == 0 { default } else { v })
            } else {
                let v = n.as_f64().ok_or_else(bad)?;
                Ok(if v == 0.0 { default } else { v.trunc() as i64 })
            }
        }
        // `int()` also takes single underscores between digits.
        Some(Value::String(s)) => {
            let digits = s.trim();
            let grouped = !digits.split('_').any(|part| part.trim_start_matches(['+', '-']).is_empty());
            if grouped { digits.replace('_', "").parse().map_err(|_| bad()) } else { Err(bad()) }
        }
        Some(_) => Err(bad()),
    }
}

enum Loaded {
    Text(String),
    Image(Vec<u8>, &'static str),
}

pub async fn run(args: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
    arguments(&args, "path offset limit max_dim", &[])?;
    let dim = match args.get("max_dim") {
        None => 1200,
        Some(v) => v
            .as_u64()
            .filter(|d| (1..=1800).contains(d))
            .ok_or_else(|| ToolError::new("max_dim must be an integer from 1 to 1800"))? as u32,
    };
    let given = args.get("path").and_then(Value::as_str).unwrap_or_default().to_owned();
    // Reads may leave the workspace; permission rules gate them.
    let path = resolve(&ctx, &given, true)?;
    let shown = display(&ctx, &path, &given);
    if args.get("offset").is_some_and(Value::is_boolean) || args.get("limit").is_some_and(Value::is_boolean) {
        return Err(ToolError::new("offset and limit must be integers"));
    }
    let offset = integer(args.get("offset"), 1)?;
    let limit = integer(args.get("limit"), DEFAULT_LIMIT)?;
    if offset < 1 || limit < 1 {
        return Err(ToolError::new("offset and limit must be positive"));
    }
    let loaded = {
        let (path, shown, cwd_changed) = (path.clone(), shown.clone(), ctx.cwd_changed);
        blocking(move || load(&path, &shown, offset as usize, limit as usize, cwd_changed)).await?
    };
    match loaded {
        None => Err(ToolError(format!("{shown} does not exist{}", suggest::did_you_mean(&ctx, &path, None).await))),
        Some(Loaded::Text(text)) => Ok(text.into()),
        Some(Loaded::Image(data, mime)) => image_output(&ctx, &path, &shown, data, mime, dim).await,
    }
}

fn load(path: &Path, shown: &str, offset: usize, limit: usize, cwd_changed: bool) -> Result<Option<Loaded>, ToolError> {
    if path.is_dir() {
        let mut entries: Vec<String> = std::fs::read_dir(path)
            .map_err(io_error(path))?
            .filter_map(Result::ok)
            .map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if e.path().is_dir() { name + "/" } else { name }
            })
            .collect();
        entries.sort();
        let prefix = format!("{shown} is a directory ({} entries):\n", entries.len());
        let refs: Vec<&str> = entries.iter().map(String::as_str).collect();
        return page(prefix, &refs, offset, limit, true).map(|t| Some(Loaded::Text(t)));
    }
    if !path.is_file() {
        return Ok(None);
    }
    let data = std::fs::read(path).map_err(io_error(path))?;
    if let Some(mime) = image_mime(&data) {
        return Ok(Some(Loaded::Image(data, mime)));
    }
    if data.iter().take(8192).any(|&b| b == 0) {
        return Err(ToolError(format!("{shown} looks binary ({} bytes)", data.len())));
    }
    let text = String::from_utf8_lossy(&data);
    let lines = py::splitlines(&text);
    let version = file_version(&data);
    if lines.is_empty() {
        return Ok(Some(Loaded::Text(format!("[version {version}]\n{shown} is empty"))));
    }
    if offset > lines.len() {
        return Err(ToolError(format!("offset {offset} is past the end of {shown} ({} lines)", lines.len())));
    }
    let mut prefix = format!("[version {version}]\n");
    if cwd_changed {
        prefix.push_str(&format!("[path: {shown}]\n"));
    }
    page(prefix, &lines, offset, limit, false).map(|t| Some(Loaded::Text(t)))
}

fn page(prefix: String, lines: &[&str], offset: usize, limit: usize, directory: bool) -> Result<String, ToolError> {
    let total = lines.len();
    let unit = if directory { "entries" } else { "lines" };
    if offset > total && offset != 1 {
        return Err(ToolError(format!("offset {offset} is past the end ({total} {unit})")));
    }
    let mut used = py::len(&prefix);
    let mut rows: Vec<String> = Vec::new();
    let mut footer = String::new();
    for n in offset..=total.min(offset.saturating_add(limit - 1)) {
        let mut line = lines[n - 1].to_owned();
        let row = if directory {
            line
        } else {
            let count = py::len(&line);
            if count > MAX_LINE_CHARS {
                line = format!(
                    "{} [… line clipped at {MAX_LINE_CHARS} of {count} characters; read cannot show the rest]",
                    py::head(&line, MAX_LINE_CHARS)
                );
            }
            format!("{n:>6}\t{line}")
        };
        let hint = if n < total { format!("; continue at offset={}", n + 1) } else { String::new() };
        let suffix = if offset > 1 || !hint.is_empty() {
            format!("\n[{unit} {offset}–{n} of {total}{hint}]")
        } else {
            String::new()
        };
        used += py::len(&row) + usize::from(!rows.is_empty());
        if used + py::len(&suffix) > MAX_OUTPUT_CHARS {
            break;
        }
        rows.push(row);
        footer = suffix;
    }
    Ok(prefix + &rows.join("\n") + &footer)
}

fn scale(data: Vec<u8>, mut mime: &'static str, dim: u32) -> Result<(Vec<u8>, &'static str, String), ToolError> {
    let fail = |e: image::ImageError| ToolError(format!("cannot resize image: {e}"));
    let reader = image::ImageReader::new(Cursor::new(&data))
        .with_guessed_format()
        .map_err(|e| ToolError(format!("cannot resize image: {e}")))?;
    let mut decoder = reader.into_decoder().map_err(fail)?;
    let (width, height) = decoder.dimensions();
    let size = format!("{width}×{height}");
    if width.max(height) <= dim {
        let note = format!("original {size}, sent {size}");
        drop(decoder);
        return Ok((data, mime, note));
    }
    let orientation = decoder.orientation().map_err(fail)?;
    let mut picture = image::DynamicImage::from_decoder(decoder).map_err(fail)?;
    picture.apply_orientation(orientation);
    let picture = picture.resize(dim, dim, image::imageops::FilterType::Lanczos3);
    let mut out = Cursor::new(Vec::new());
    if mime == "image/jpeg" {
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
        picture.to_rgb8().write_with_encoder(encoder).map_err(fail)?;
    } else {
        mime = "image/png";
        picture.to_rgba8().write_to(&mut out, image::ImageFormat::Png).map_err(fail)?;
    }
    let note = format!("original {size}, sent {}×{} (first frame)", picture.width(), picture.height());
    Ok((out.into_inner(), mime, note))
}

/// An image file goes to the model as an image, stored as an artifact like any tool image.
async fn image_output(
    ctx: &ToolContext,
    path: &Path,
    shown: &str,
    data: Vec<u8>,
    mime: &'static str,
    dim: u32,
) -> Result<ToolOutput, ToolError> {
    let Some(save) = ctx.save_media.clone() else {
        let place = if ctx.model_visible {
            "images cannot be shown outside a session"
        } else {
            "a code cell cannot show images; call `read` directly, outside `code`, to see it"
        };
        return Err(ToolError(format!("{shown} is an image ({mime}, {} bytes); {place}", data.len())));
    };
    let (data, mime, dimensions) = blocking(move || scale(data, mime, dim)).await?;
    let name = if mime == "image/png" { path.with_extension("png") } else { path.to_owned() };
    let name = name.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let artifact = save(&data, mime, &name).map_err(|e| {
        ToolError(format!("{shown} is an image ({mime}, {} bytes) that cannot be shown: {e}", data.len()))
    })?;
    let prefix = if ctx.cwd_changed { format!("[path: {shown}]\n") } else { String::new() };
    Ok(ToolOutput {
        text: format!(
            "{prefix}[image {shown} ({mime}, {} bytes; {dimensions}) saved as artifact {artifact}]",
            data.len()
        ),
        media: vec![Media { artifact, mime: mime.into(), name, data_url: None }],
        ..ToolOutput::default()
    })
}
