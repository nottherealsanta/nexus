//! A shared PNG artifact for diagrams.
//!
//! SVG is the source of truth, but terminals and single-text-engine native
//! views cannot all draw it: a terminal may only offer half blocks, and the
//! NSH native SVG backend deliberately omits text. This module draws the SVG
//! into a PNG with the same bundled font on every platform, so both clients
//! can show one artifact rather than two renderers' interpretations.
//!
//! Everything is bounded: source and SVG limits come from [`super::svg`], the
//! raster has a pixel budget, the PNG has a byte limit, images are not
//! resolved, and a panic in resvg becomes an error. A diagram that would
//! shrink below [`RasterOptions::min_scale`] is refused so the caller can show
//! its source instead of illegible noise.

use std::{
    fmt,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, OnceLock},
};

use resvg::usvg::{self, fontdb};

use super::svg::{self, Error as SvgError, Options, Theme};

/// The widest raster side, and the most pixels in all. The PNG limit matches
/// the clients' 8 MiB image limit.
pub const MAX_SIDE: u32 = 4096;
pub const MAX_PIXELS: u32 = 16_000_000;
pub const MAX_PNG_BYTES: usize = 8 * 1024 * 1024;
/// The most a small diagram is enlarged, so a tiny flowchart does not become
/// a blur of giant labels.
pub const MAX_SCALE: f32 = 3.0;

const FONT_REGULAR: &[u8] = include_bytes!("../fonts/MonaspaceArgon-Regular.otf");
const FONT_BOLD: &[u8] = include_bytes!("../fonts/MonaspaceArgon-Bold.otf");
// Monaspace has no emoji, so labels with emoji would otherwise draw `.notdef`
// boxes. Noto Emoji is the monochrome fallback: outlines in the label's own
// colour, no platform font lookup and no colour-bitmap renderer.
const FONT_EMOJI: &[u8] = include_bytes!("../fonts/NotoEmoji-Variable.ttf");

/// The space a client has for a diagram, in CSS pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RasterOptions {
    /// The available width in CSS pixels.
    pub width: u32,
    /// The available height in CSS pixels. A tall diagram is scaled down to
    /// fit both.
    pub max_height: u32,
    /// Device pixels per CSS pixel. A retina client sets 2 so the image is
    /// rasterized at the resolution it is displayed at, not upscaled.
    pub pixel_ratio: f32,
    /// The smallest scale at which labels are still legible. Below it the
    /// caller shows the source.
    pub min_scale: f32,
}

impl Default for RasterOptions {
    fn default() -> Self {
        Self {
            width: 640,
            max_height: 4096,
            pixel_ratio: 1.0,
            min_scale: 0.5,
        }
    }
}

/// A PNG image and the CSS-pixel size it was drawn for.
#[derive(Clone, Debug, PartialEq)]
pub struct Raster {
    /// PNG bytes, RGBA with a transparent background.
    pub png: Vec<u8>,
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// The width the caller should reserve, in CSS pixels, before rounding.
    pub css_width: f64,
    /// The height the caller should reserve, in CSS pixels, before rounding.
    pub css_height: f64,
}

/// The two RGB pixels drawn by one terminal half-block cell.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalCell {
    pub upper: [u8; 3],
    pub lower: [u8; 3],
}

/// Downsamples the shared raster to bounded terminal cells, compositing alpha
/// over the caller's canvas. Each cell represents a 10 by 20 CSS-pixel area.
pub fn terminal_cells(
    raster: &Raster,
    columns: u32,
    rows: u32,
    background: [u8; 3],
) -> Result<Vec<Vec<TerminalCell>>, RasterError> {
    if columns == 0 || columns > 160 || rows == 0 || rows > 80 {
        return Err(RasterError::TooLarge("terminal cell budget"));
    }
    if raster.png.len() > MAX_PNG_BYTES || raster.width == 0 || raster.height == 0 {
        return Err(RasterError::TooLarge("PNG byte budget"));
    }
    let decoder = png::Decoder::new(std::io::Cursor::new(&raster.png));
    let mut reader = decoder
        .read_info()
        .map_err(|e| RasterError::Draw(e.to_string()))?;
    let info = reader.info();
    if info.width > MAX_SIDE
        || info.height > MAX_SIDE
        || u64::from(info.width) * u64::from(info.height) > u64::from(MAX_PIXELS)
        || info.color_type != png::ColorType::Rgba
        || info.bit_depth != png::BitDepth::Eight
    {
        return Err(RasterError::TooLarge("RGBA pixel budget"));
    }
    let mut pixels = vec![0; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut pixels)
        .map_err(|e| RasterError::Draw(e.to_string()))?;
    let cols = ((raster.css_width / 10.0).ceil() as u32).clamp(1, columns);
    let height = ((raster.css_height / 20.0).ceil() as u32).clamp(1, rows);
    let sample = |x: u32, y: u32| {
        let x0 = (u64::from(x) * u64::from(info.width) / u64::from(cols)) as u32;
        let x1 = ((u64::from(x + 1) * u64::from(info.width) / u64::from(cols)) as u32)
            .max(x0 + 1)
            .min(info.width);
        let y0 = (u64::from(y) * u64::from(info.height) / u64::from(height * 2)) as u32;
        let y1 = ((u64::from(y + 1) * u64::from(info.height) / u64::from(height * 2)) as u32)
            .max(y0 + 1)
            .min(info.height);
        let mut rgb = [0u64; 3];
        let mut count = 0u64;
        for py in y0..y1 {
            for px in x0..x1 {
                let at = ((py * info.width + px) * 4) as usize;
                let alpha = u64::from(pixels[at + 3]);
                for c in 0..3 {
                    rgb[c] += (u64::from(pixels[at + c]) * alpha
                        + u64::from(background[c]) * (255 - alpha))
                        / 255;
                }
                count += 1;
            }
        }
        std::array::from_fn(|c| (rgb[c] / count.max(1)) as u8)
    };
    Ok((0..height)
        .map(|y| {
            (0..cols)
                .map(|x| TerminalCell {
                    upper: sample(x, y * 2),
                    lower: sample(x, y * 2 + 1),
                })
                .collect()
        })
        .collect())
}

/// Why a diagram did not become a PNG.
#[derive(Clone, Debug, PartialEq)]
pub enum RasterError {
    /// The SVG compiler declined the source.
    Compile(SvgError),
    /// The diagram would be smaller than the legibility floor.
    TooSmall { scale: f32, floor: f32 },
    /// The raster or PNG exceeded a resource limit.
    TooLarge(&'static str),
    /// The SVG could not be parsed or drawn.
    Draw(String),
    /// The bundled font is unavailable (a build mistake).
    Font,
    /// resvg or usvg panicked.
    Panicked,
}

impl fmt::Display for RasterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compile(error) => write!(f, "{error}"),
            Self::TooSmall { scale, floor } => {
                write!(
                    f,
                    "the diagram would shrink to {scale:.2}x; the floor is {floor:.2}x"
                )
            }
            Self::TooLarge(what) => write!(f, "the diagram {what} is too large"),
            Self::Draw(message) => write!(f, "the diagram could not be drawn: {message}"),
            Self::Font => f.write_str("the bundled diagram font is unavailable"),
            Self::Panicked => f.write_str("the diagram rasterizer panicked"),
        }
    }
}

impl std::error::Error for RasterError {}

#[cfg(test)]
mod terminal_tests {
    use super::*;

    fn raster(pixels: &[u8]) -> Raster {
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 1, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(pixels)
                .unwrap();
        }
        Raster {
            png,
            width: 1,
            height: 2,
            css_width: 10.0,
            css_height: 20.0,
        }
    }

    #[test]
    fn cells_keep_both_pixel_halves_and_composite_transparency() {
        let raster = raster(&[255, 0, 0, 255, 0, 255, 0, 0]);
        let cells = terminal_cells(&raster, 80, 40, [11, 12, 13]).unwrap();
        assert_eq!(
            cells,
            vec![vec![TerminalCell {
                upper: [255, 0, 0],
                lower: [11, 12, 13]
            }]]
        );
    }

    #[test]
    fn cells_respect_the_output_budget() {
        let mut raster = raster(&[255; 8]);
        raster.css_width = 1000.0;
        raster.css_height = 1000.0;
        let cells = terminal_cells(&raster, 2, 3, [0; 3]).unwrap();
        assert_eq!(cells.len(), 3);
        assert!(cells.iter().all(|row| row.len() == 2));
        assert!(cells
            .iter()
            .flatten()
            .all(|cell| cell.upper == [255; 3] && cell.lower == [255; 3]));
    }

    #[test]
    fn cells_refuse_invalid_budgets_and_images() {
        let mut raster = raster(&[255; 8]);
        for (columns, rows) in [(0, 1), (1, 0), (161, 1), (1, 81)] {
            assert!(terminal_cells(&raster, columns, rows, [0; 3]).is_err());
        }
        raster.png = vec![0];
        assert!(terminal_cells(&raster, 1, 1, [0; 3]).is_err());
    }
}

impl From<SvgError> for RasterError {
    fn from(error: SvgError) -> Self {
        Self::Compile(error)
    }
}

fn fonts() -> Arc<fontdb::Database> {
    static FONTS: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut database = fontdb::Database::new();
            database.load_font_data(FONT_REGULAR.to_vec());
            database.load_font_data(FONT_BOLD.to_vec());
            database.load_font_data(FONT_EMOJI.to_vec());
            Arc::new(database)
        })
        .clone()
}

/// Compiles `source` and draws it into a PNG at a size that fits
/// `options.width` x `options.max_height`, never enlarged beyond
/// [`MAX_SCALE`] and never shrunk below `options.min_scale`.
pub fn render_png(
    source: &str,
    theme: &Theme,
    options: &RasterOptions,
) -> Result<Raster, RasterError> {
    let width = options.width.clamp(16, MAX_SIDE);
    let max_height = options.max_height.clamp(16, MAX_SIDE);
    let ratio = if options.pixel_ratio.is_finite() {
        options.pixel_ratio.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let floor = options.min_scale.clamp(0.05, 1.0);

    let diagram = svg::render(
        source,
        &Options {
            max_width: Some(f64::from(width)),
            ..Options::default()
        },
    )?;
    // The raster loads only the bundled family, so use it regardless of the
    // client's UI font: both clients then draw the same labels.
    let mut raster_theme = theme.clone();
    raster_theme.font = "Monaspace Argon".into();
    let themed = svg::resolve_theme(&diagram.svg, &raster_theme)?;

    catch_unwind(AssertUnwindSafe(|| {
        draw(&themed, width, max_height, ratio, floor)
    }))
    .map_err(|_| RasterError::Panicked)?
}

fn draw(
    themed: &str,
    width: u32,
    max_height: u32,
    ratio: f32,
    floor: f32,
) -> Result<Raster, RasterError> {
    let database = fonts();
    if database.faces().next().is_none() {
        return Err(RasterError::Font);
    }
    let usvg_options = usvg::Options {
        fontdb: database,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_str(themed, &usvg_options)
        .map_err(|e| RasterError::Draw(e.to_string()))?;
    let size = tree.size();
    let (source_width, source_height) = (f64::from(size.width()), f64::from(size.height()));
    if !(source_width > 0.0 && source_height > 0.0) {
        return Err(RasterError::Draw("the SVG has no area".into()));
    }

    // The layout box and the legibility floor are in CSS pixels; `scale` is
    // device pixels per source pixel, so the ratio multiplies both.
    let ratio = f64::from(ratio);
    let mut scale = (f64::from(width) * ratio / source_width)
        .min(f64::from(max_height) * ratio / source_height)
        .min(f64::from(MAX_SCALE) * ratio) as f32;
    if f64::from(scale) / ratio < f64::from(floor) {
        return Err(RasterError::TooSmall { scale, floor });
    }

    let sizes = |scale: f32| {
        (
            (source_width * f64::from(scale)).ceil().max(1.0) as u32,
            (source_height * f64::from(scale)).ceil().max(1.0) as u32,
        )
    };
    let (mut pixel_width, mut pixel_height) = sizes(scale);
    // Shrink until the side and pixel budgets hold, keeping the aspect.
    while pixel_width > MAX_SIDE
        || pixel_height > MAX_SIDE
        || u64::from(pixel_width) * u64::from(pixel_height) > u64::from(MAX_PIXELS)
    {
        scale *= 0.9;
        if f64::from(scale) / ratio < f64::from(floor) {
            return Err(RasterError::TooSmall { scale, floor });
        }
        (pixel_width, pixel_height) = sizes(scale);
    }

    let Some(mut pixmap) = resvg::tiny_skia::Pixmap::new(pixel_width, pixel_height) else {
        return Err(RasterError::TooLarge("raster"));
    };
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );

    // `Pixmap::data()` is premultiplied alpha; a PNG holds straight alpha.
    // Encoding it directly darkens every semi-transparent fill (subgraphs) and
    // antialiased edge. `encode_png` demultiplies first.
    let png = pixmap
        .encode_png()
        .map_err(|e| RasterError::Draw(e.to_string()))?;
    if png.len() > MAX_PNG_BYTES {
        return Err(RasterError::TooLarge("PNG"));
    }

    Ok(Raster {
        png,
        width: pixel_width,
        height: pixel_height,
        css_width: source_width * f64::from(scale) / ratio,
        css_height: source_height * f64::from(scale) / ratio,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOW: &str = "flowchart TD\n  Client --> Core --> Store\n";
    const PIE: &str = "pie title Traffic\n  \"Reads\" : 3\n  \"Writes\" : 1\n";

    fn theme() -> Theme {
        Theme {
            background: "#18181b".into(),
            foreground: "#e4e4e7".into(),
            muted: "#a1a1aa".into(),
            line: "#71717a".into(),
            border: "#52525b".into(),
            surface: "#27272a".into(),
            surface_alt: "#3f3f46".into(),
            accent: "#e4e4e7".into(),
            critical: "#f87171".into(),
            font: "Monaspace Argon".into(),
            ..Theme::default()
        }
    }

    fn raster(source: &str) -> Raster {
        render_png(
            source,
            &theme(),
            &RasterOptions {
                width: 640,
                max_height: 2048,
                pixel_ratio: 1.0,
                min_scale: 0.5,
            },
        )
        .unwrap()
    }

    #[test]
    fn draws_flowchart_and_pie_as_png() {
        for source in [FLOW, PIE] {
            let raster = raster(source);
            assert!(raster.png.starts_with(b"\x89PNG\r\n\x1a\n"));
            assert!(raster.width > 0 && raster.height > 0);
            assert!(raster.png.len() <= MAX_PNG_BYTES);
            let decoder = png::Decoder::new(std::io::Cursor::new(&raster.png));
            let mut reader = decoder.read_info().unwrap();
            let mut pixels = vec![0; reader.output_buffer_size()];
            let info = reader.next_frame(&mut pixels).unwrap();
            assert_eq!((info.width, info.height), (raster.width, raster.height));
            let channels = match info.color_type {
                png::ColorType::Rgba => 4,
                png::ColorType::Rgb => 3,
                other => panic!("unexpected {other:?}"),
            };
            assert!(
                pixels.chunks(channels).any(|p| p[channels - 1] > 0),
                "the PNG has no ink: {source}"
            );
        }
    }

    #[test]
    fn a_wide_gantt_scales_down_to_the_column() {
        let source = "gantt\n dateFormat YYYY-MM-DD\n Build :a, 2024-01-01, 2d\n";
        let raster = raster(source);
        assert!(raster.width <= 640, "{}", raster.width);
        assert!(raster.height > 0);
    }

    #[test]
    fn output_is_deterministic() {
        assert_eq!(raster(FLOW), raster(FLOW));
    }

    #[test]
    fn a_retina_ratio_rasterizes_more_pixels_at_the_same_css_size() {
        let options = |pixel_ratio| RasterOptions {
            width: 640,
            max_height: 2048,
            pixel_ratio,
            min_scale: 0.5,
        };
        let one = render_png(FLOW, &theme(), &options(1.0)).unwrap();
        let two = render_png(FLOW, &theme(), &options(2.0)).unwrap();
        assert!((two.css_width - one.css_width).abs() <= 1.0);
        assert!((two.css_height - one.css_height).abs() <= 1.0);
        assert!(
            two.width >= one.width * 2 - 2,
            "{} vs {}",
            two.width,
            one.width
        );
        assert!(two.height >= one.height * 2 - 2);
    }

    #[test]
    fn a_too_narrow_column_is_refused_for_the_source_fallback() {
        let error = render_png(
            FLOW,
            &theme(),
            &RasterOptions {
                width: 24,
                max_height: 2048,
                pixel_ratio: 1.0,
                min_scale: 0.5,
            },
        )
        .unwrap_err();
        assert!(matches!(error, RasterError::TooSmall { .. }), "{error:?}");
    }

    #[test]
    fn invalid_and_unsupported_sources_keep_their_compile_error() {
        assert!(matches!(
            render_png("not a diagram", &theme(), &RasterOptions::default()),
            Err(RasterError::Compile(_))
        ));
    }

    #[test]
    fn no_external_images_are_resolved() {
        let source = "flowchart TD\n  A[One] --> B[Two]\n  click A \"https://example.test/x\"\n";
        let raster = raster(source);
        assert!(raster.png.starts_with(b"\x89PNG"));
    }

    #[test]
    fn themed_svg_keeps_its_text_nodes() {
        let diagram = svg::render(FLOW, &Options::default()).unwrap();
        let themed = svg::resolve_theme(&diagram.svg, &theme()).unwrap();
        let usvg_options = usvg::Options {
            fontdb: fonts(),
            ..usvg::Options::default()
        };
        let tree = usvg::Tree::from_str(&themed, &usvg_options).unwrap();
        fn texts(group: &usvg::Group) -> usize {
            group
                .children()
                .iter()
                .map(|node| match node {
                    usvg::Node::Text(_) => 1,
                    usvg::Node::Group(group) => texts(group),
                    _ => 0,
                })
                .sum()
        }
        assert!(texts(tree.root()) >= 3, "the labels were dropped");
    }

    #[test]
    fn theme_colours_reach_the_pixels() {
        let raster = raster(FLOW);
        let decoder = png::Decoder::new(std::io::Cursor::new(&raster.png));
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).unwrap();
        let channels = match info.color_type {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            other => panic!("unexpected {other:?}"),
        };
        // The foreground is #e4e4e7; antialiasing means exact matches are
        // sparse, but some pixel is close to it.
        assert!(
            pixels
                .chunks(channels)
                .any(|p| p[0] > 180 && p[1] > 180 && p[2] > 180),
            "no light ink in {info:?}"
        );
    }

    #[test]
    fn semi_transparent_fills_stay_straight_alpha() {
        // A subgraph fill is `--ondine-surface-alt` at 50% opacity. Encoding
        // tiny-skia's premultiplied pixels as straight-alpha PNG darkened it;
        // at alpha ~128 the light grey must still be light, not its half.
        let source = "flowchart TD\n  subgraph Group[Group]\n    A[Client] --> B[Core]\n  end\n";
        let mut light = theme();
        light.background = "#ffffff".into();
        light.surface_alt = "#cccccc".into();
        let raster = render_png(
            source,
            &light,
            &RasterOptions {
                width: 640,
                max_height: 2048,
                pixel_ratio: 1.0,
                min_scale: 0.5,
            },
        )
        .unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&raster.png));
        let mut reader = decoder.read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).unwrap();
        let channels = match info.color_type {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            other => panic!("unexpected {other:?}"),
        };
        if channels == 4 {
            let light_fill = pixels
                .chunks(4)
                .any(|p| (110..=140).contains(&p[3]) && p[0] > 180 && p[1] > 180 && p[2] > 180);
            assert!(light_fill, "premultiplied fill leaked into the PNG");
        }
    }

    #[test]
    fn an_unsafe_theme_is_a_compile_error_not_markup() {
        let error = render_png(
            FLOW,
            &Theme {
                background: "#fff\" onload=\"alert(1)".into(),
                ..theme()
            },
            &RasterOptions::default(),
        )
        .unwrap_err();
        assert!(
            matches!(error, RasterError::Compile(SvgError::UnsafeTheme { .. })),
            "{error:?}"
        );
    }

    #[test]
    fn emoji_labels_keep_their_text_and_draw_fallback_outlines() {
        const EMOJI: [&str; 5] = ["🌙", "🦉", "🐭", "🧀", "🌱"];
        let source = "flowchart TD\n  A[🌙 Owl 🦉] --> B[Mouse 🐭 Cheese 🧀 Sprout 🌱]\n";
        let diagram = svg::render(source, &Options::default()).unwrap();
        // Ondine leaves the label text alone; the missing glyphs are a font
        // problem in the raster, not a compiler substitution.
        for emoji in EMOJI {
            assert!(diagram.svg.contains(emoji), "Ondine dropped {emoji}");
        }

        let themed = svg::resolve_theme(&diagram.svg, &theme()).unwrap();
        let tree = usvg::Tree::from_str(
            &themed,
            &usvg::Options {
                fontdb: fonts(),
                ..usvg::Options::default()
            },
        )
        .unwrap();

        fn count_paths(group: &usvg::Group) -> usize {
            group
                .children()
                .iter()
                .map(|node| match node {
                    usvg::Node::Path(_) => 1,
                    usvg::Node::Group(group) => count_paths(group),
                    _ => 0,
                })
                .sum()
        }

        fn collect(
            tree: &usvg::Tree,
            group: &usvg::Group,
            seen: &mut std::collections::BTreeMap<String, (Vec<String>, u16)>,
            paths: &mut usize,
        ) {
            for node in group.children() {
                match node {
                    usvg::Node::Text(text) => {
                        *paths += count_paths(text.flattened());
                        for span in text.layouted() {
                            for glyph in &span.positioned_glyphs {
                                if !EMOJI.contains(&glyph.text.as_str()) {
                                    continue;
                                }
                                let face = tree.fontdb().face(glyph.font).expect("a glyph font");
                                seen.insert(
                                    glyph.text.clone(),
                                    (
                                        face.families
                                            .iter()
                                            .map(|(name, _)| name.clone())
                                            .collect(),
                                        glyph.id.0,
                                    ),
                                );
                            }
                        }
                    }
                    usvg::Node::Group(group) => collect(tree, group, seen, paths),
                    _ => {}
                }
            }
        }

        let mut seen = std::collections::BTreeMap::new();
        let mut paths = 0;
        collect(&tree, tree.root(), &mut seen, &mut paths);
        for emoji in EMOJI {
            let (families, glyph) = seen
                .get(emoji)
                .unwrap_or_else(|| panic!("no glyph for {emoji}"));
            assert!(
                families.iter().any(|family| family == "Noto Emoji"),
                "{emoji} was not drawn by the fallback: {families:?}"
            );
            assert_ne!(*glyph, 0, "{emoji} fell back to .notdef (the tofu box)");
        }
        assert!(paths > 0, "the labels were flattened to no paths");
    }
}
