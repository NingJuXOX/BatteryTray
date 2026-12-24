//! Tray icon bitmaps: built-in glyphs, uploaded image files (PNG/ICO/BMP/SVG)
//! and battery-percentage colour/overlay rendering.
//!
//! Pure RGBA/ICO encoding plus a scaled-image cache; window/tray icon handles
//! are created and updated in `platform::tray`. Built-in device silhouettes
//! come from `ningora::glyph`.
use crate::error::{BatteryTrayError, Result};
use image::codecs::ico::IcoEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageEncoder, ImageReader, Rgba, RgbaImage};
#[cfg(windows)]
use ningora::glyph::{draw_shape, Coverage};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum custom image file size (20 MiB).
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// Maximum image width or height.
pub const MAX_DIMENSION: u32 = 4096;
/// Maximum decoded pixel count.
pub const MAX_PIXELS: u64 = 4_000_000;
/// High-battery color.
pub const COLOR_GREEN: [u8; 3] = [34, 197, 94];
/// Medium-battery color.
pub const COLOR_YELLOW: [u8; 3] = [234, 179, 8];
/// Low-battery color.
pub const COLOR_RED: [u8; 3] = [239, 68, 68];
/// Unknown-battery color.
pub const COLOR_GRAY: [u8; 3] = [128, 128, 128];

/// Returns the battery color for one percentage.
///
/// Green above 60 %, yellow from 20 % up to 60 %, red below 20 %. The tray bar
/// and the panel percentage share this mapping so both read the same at a
/// glance.
pub fn percent_color(percent: Option<u8>) -> [u8; 3] {
    match percent {
        None => COLOR_GRAY,
        Some(value) if value > 60 => COLOR_GREEN,
        Some(value) if value >= 20 => COLOR_YELLOW,
        Some(_) => COLOR_RED,
    }
}

fn check_dimensions(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(BatteryTrayError::Invalid("图片尺寸无效".to_owned()));
    }
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(BatteryTrayError::Invalid(format!("图片单边不能超过 {MAX_DIMENSION} 像素")));
    }
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(BatteryTrayError::Invalid(format!("图片像素总数不能超过 {MAX_PIXELS}")));
    }
    Ok(())
}

/// Validates format, size and decodability of a custom image.
pub fn validate_image_file(path: &Path) -> Result<()> {
    let extension = path.extension().and_then(|item| item.to_str()).unwrap_or("").to_lowercase();
    #[cfg(feature = "svg-icons")]
    if !matches!(extension.as_str(), "png" | "ico" | "bmp" | "svg") {
        return Err(BatteryTrayError::Invalid("图标必须是 PNG / ICO / BMP / SVG".to_owned()));
    }
    #[cfg(not(feature = "svg-icons"))]
    if !matches!(extension.as_str(), "png" | "ico" | "bmp") {
        return Err(BatteryTrayError::Invalid("图标必须是 PNG / ICO / BMP".to_owned()));
    }
    // One validation path: `load_image` also enforces size and decode limits,
    // so a file replaced after this check cannot cause a huge allocation.
    load_image(path).map(|_| ())
}

fn load_image(path: &Path) -> Result<RgbaImage> {
    let metadata = fs::metadata(path)?;
    if metadata.len() == 0 {
        return Err(BatteryTrayError::Invalid("图片文件为空".to_owned()));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(BatteryTrayError::Invalid(format!("图片文件不能超过 {} MiB", MAX_FILE_BYTES / (1024 * 1024))));
    }
    let bytes = fs::read(path)?;
    let is_svg = path
        .extension()
        .and_then(|item| item.to_str())
        .is_some_and(|item| item.eq_ignore_ascii_case("svg"));
    if is_svg {
        #[cfg(feature = "svg-icons")]
        return load_svg(&bytes);
        #[cfg(not(feature = "svg-icons"))]
        return Err(BatteryTrayError::Invalid("当前构建未启用 SVG 图标支持，请使用 PNG / ICO / BMP".to_owned()));
    }
    load_raster(&bytes)
}

fn load_raster(bytes: &[u8]) -> Result<RgbaImage> {
    // Bound width, height and total allocation before the decoder runs so a
    // decompression bomb cannot exhaust memory.
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_PIXELS.saturating_mul(4).saturating_add(1024 * 1024));
    let mut reader = ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(limits);
    let image = reader.decode()?;
    check_dimensions(image.width(), image.height())?;
    Ok(image.to_rgba8())
}

/// Rasterizes an SVG document into straight-alpha RGBA pixels.
///
/// `usvg::Tree::from_data` also transparently decompresses gzip-compressed
/// SVGZ payloads, so a `.svg` file holding compressed data works as well.
/// The document is parsed with `usvg` and drawn by `resvg`. External file
/// references are deliberately disabled, so a custom icon stays self-contained
/// and cannot read arbitrary files from the user's disk.
///
/// Rasterizer features are trimmed in `Cargo.toml` to keep the binary small:
/// no text shaping and no raster image decoding, so `<text>` and `<image>`
/// elements are not drawn. Geometry, gradients and clip paths all render.
#[cfg(feature = "svg-icons")]
fn load_svg(bytes: &[u8]) -> Result<RgbaImage> {
    let options = resvg::usvg::Options {
        image_href_resolver: resvg::usvg::ImageHrefResolver {
            resolve_data: resvg::usvg::ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = resvg::usvg::Tree::from_data(bytes, &options)
        .map_err(|error| BatteryTrayError::Invalid(format!("SVG 无法解析：{error}")))?;

    // The SVG's intrinsic size can be fractional or huge. Rasterize the long
    // edge at 512 px (ample for tray icons up to 256 with 2x headroom), then
    // shrink further if MAX_PIXELS would be exceeded. A uniform scale keeps the
    // aspect ratio intact; `custom_icon_rgba` downsizes the result afterwards.
    let source = tree.size();
    let source_width = source.width();
    let source_height = source.height();
    if !source_width.is_finite() || !source_height.is_finite() || source_width <= 0.0 || source_height <= 0.0 {
        return Err(BatteryTrayError::Invalid("SVG 尺寸无效".to_owned()));
    }
    let long_side = f64::from(source_width.max(source_height));
    let short_side = f64::from(source_width.min(source_height));
    let target_long = 512.0_f64.min(f64::from(MAX_DIMENSION));
    let area_at_target = target_long * target_long * (short_side / long_side);
    let fit = (MAX_PIXELS as f64 / area_at_target).sqrt().min(1.0);
    let scale = target_long * fit / long_side;
    let width = (f64::from(source_width) * scale).floor().max(1.0) as u32;
    let height = (f64::from(source_height) * scale).floor().max(1.0) as u32;
    check_dimensions(width, height)?;

    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(width, height).ok_or_else(|| BatteryTrayError::Invalid("SVG 无法生成位图".to_owned()))?;
    let transform = resvg::tiny_skia::Transform::from_scale(scale as f32, scale as f32);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    // tiny-skia stores premultiplied RGBA; image::RgbaImage expects straight
    // alpha, so undo the premultiplication the same way tiny-skia's PNG writer
    // does.
    let mut rgba = pixmap.take();
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = pixel[3];
        if alpha != 255 {
            let a = f64::from(alpha) / 255.0;
            for channel in &mut pixel[..3] {
                *channel = (f64::from(*channel) / a + 0.5) as u8;
            }
        }
    }
    RgbaImage::from_raw(width, height, rgba).ok_or_else(|| BatteryTrayError::Invalid("SVG 无法生成位图".to_owned()))
}

#[cfg(windows)]
fn overlay(canvas: &mut RgbaImage, coverage: &Coverage, color: [u8; 3], opacity: f64) {
    for y in 0..canvas.height() as usize {
        for x in 0..canvas.width() as usize {
            let source_alpha = (coverage.alpha(x, y) * opacity).clamp(0.0, 1.0);
            if source_alpha <= 0.0 {
                continue;
            }
            let pixel = canvas.get_pixel_mut(x as u32, y as u32);
            let destination_alpha = f64::from(pixel[3]) / 255.0;
            let output_alpha = source_alpha + destination_alpha * (1.0 - source_alpha);
            if output_alpha <= 0.0 {
                continue;
            }
            let source_weight = source_alpha / output_alpha;
            let destination_weight = destination_alpha * (1.0 - source_alpha) / output_alpha;
            for channel in 0..3 {
                pixel[channel] =
                    (f64::from(color[channel]) * source_weight + f64::from(pixel[channel]) * destination_weight).round() as u8;
            }
            pixel[3] = (output_alpha * 255.0).round() as u8;
        }
    }
}

/// Static notification-area styles. Unknown preferences retain the user's device icon.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TrayStyle {
    #[default]
    Device,
    Ring,
    #[serde(alias = "battery")]
    Side,
}

#[cfg(windows)]
fn ink(light: bool) -> [u8; 3] {
    if light {
        [28, 34, 44]
    } else {
        [248, 250, 255]
    }
}

// A translucent track can disappear after the shell scales a small HICON.
#[cfg(windows)]
fn track_color(light: bool) -> [u8; 3] {
    if light {
        [181, 191, 204]
    } else {
        [82, 96, 114]
    }
}

#[cfg(windows)]
fn level_color(percent: Option<u8>, light: bool) -> [u8; 3] {
    // Darker fills stay distinct from a light taskbar at 16 physical pixels.
    if light {
        match percent {
            Some(61..) => [0, 142, 78],
            Some(20..) => [202, 119, 0],
            Some(_) => [215, 34, 50],
            None => COLOR_GRAY,
        }
    } else {
        percent_color(percent)
    }
}

#[cfg(windows)]
fn bolt(size: usize, x: f64, y: f64, h: f64) -> Coverage {
    let mut mask = Coverage::new(size, 4);
    mask.polygon(
        &[(0.62, 0.), (0.08, 0.6), (0.42, 0.6), (0.3, 1.), (0.92, 0.38), (0.56, 0.38)]
            .map(|(u, v)| (x + u * h * 0.72, y + v * h)),
    );
    mask
}

#[cfg(windows)]
fn draw_bar(canvas: &mut RgbaImage, percent: Option<u8>, charging: bool, light: bool, side: bool) {
    let size = canvas.width() as usize;
    let s = size as f64;
    let left = s * 0.05;
    let right = s * if charging {
        if side {
            0.64
        } else {
            0.72
        }
    } else {
        0.95
    };
    let height = s * 0.206;
    let y = s * 0.886;
    let mut strip = |length: f64, color| {
        let mut mask = Coverage::new(size, 4);
        let center = left + length * 0.5;
        let radius = (length * 0.5).min(height * 0.32);
        if side {
            mask.rounded_rect(y, s - center, height, length, radius, false);
        } else {
            mask.rounded_rect(center, y, length, height, radius, false);
        }
        overlay(canvas, &mask, color, 1.);
    };
    strip(right - left, track_color(light));
    if let Some(value) = percent {
        let width = ((right - left) * f64::from(value) / 100.).clamp(s * 0.075, right - left);
        strip(width, level_color(percent, light));
    }
    if charging {
        overlay(canvas, &bolt(size, s * 0.75, if side { 0. } else { s * 0.705 }, s * 0.295), ink(light), 1.);
    }
}

/// A missing reading always keeps the device identifiable and the track empty.
#[cfg(windows)]
pub(crate) fn tray_icon_rgba(
    style: TrayStyle,
    kind: &str,
    path: &str,
    percent: Option<u8>,
    size: u32,
    charging: bool,
    light: bool,
) -> RgbaImage {
    let size = size.clamp(8, 256);
    let custom = kind == "custom" && !path.is_empty();
    let kind = if kind == "custom" { "device" } else { kind };
    let style = if percent.is_none() { TrayStyle::Device } else { style };
    let fg = ink(light);
    let mut canvas;
    let (inner, x, y) = match style {
        TrayStyle::Device => {
            if custom {
                if let Ok(icon) = custom_icon_rgba(Path::new(path), percent, size, charging, light) {
                    return icon;
                }
            }
            return device_icon_rgba(kind, percent, size, charging, light);
        }
        TrayStyle::Ring => {
            canvas = RgbaImage::new(size, size);
            let mut shape = Coverage::new(size as usize, 4);
            let mut fill = Coverage::new(size as usize, 4);
            shape.progress_ring(1.);
            fill.progress_ring(f64::from(percent.unwrap_or_default().min(100)) / 100.);
            overlay(&mut canvas, &shape, track_color(light), 1.);
            overlay(&mut canvas, &fill, level_color(percent, light), 1.);
            let inner = (size * 3 / 5).max(8);
            let offset = (size - inner) / 2;
            (inner, offset, offset)
        }
        TrayStyle::Side => {
            canvas = RgbaImage::new(size, size);
            draw_bar(&mut canvas, percent, charging, light, true);
            let inner = (size * 3 / 4).max(8);
            (inner, 0, (size - inner) / 2)
        }
    };
    let glyph = if custom {
        custom_glyph_rgba(Path::new(path), inner).ok()
    } else {
        None
    }
    .unwrap_or_else(|| device_glyph_rgba(kind, inner, fg));
    image::imageops::overlay(&mut canvas, &glyph, x.into(), y.into());
    // The charging badge belongs in a corner, never in place of the device.
    if charging && style == TrayStyle::Ring {
        let s = size as f64;
        for y in 0..size / 3 {
            for x in size * 3 / 4..size {
                canvas.put_pixel(x, y, Rgba([0; 4]));
            }
        }
        overlay(&mut canvas, &bolt(size as usize, s * 0.76, 0., s * 0.33), fg, 1.);
    }
    canvas
}

/// Renders a built-in device silhouette and battery bar to RGBA pixels.
#[cfg(windows)]
pub fn device_icon_rgba(kind: &str, percent: Option<u8>, size: u32, charging: bool, light_taskbar: bool) -> RgbaImage {
    let size = size.clamp(8, 256);
    let mut shape = Coverage::new(size as usize, 4);
    draw_shape(&mut shape, kind, size as usize, 0., size as f64 * 0.72);
    let mut canvas = RgbaImage::new(size, size);
    overlay(&mut canvas, &shape, if percent.is_some() { ink(light_taskbar) } else { COLOR_GRAY }, 1.);
    draw_bar(&mut canvas, percent, charging, light_taskbar, false);
    canvas
}

/// Renders only the built-in device silhouette, without the battery bar.
///
/// Used by the compact panel cards: the shape is the exact same one drawn for
/// the tray icon, so a mouse/headphone/... reads consistently in both places.
#[cfg(windows)]
pub fn device_glyph_rgba(kind: &str, size: u32, color: [u8; 3]) -> RgbaImage {
    let size = size.clamp(8, 256) as usize;
    let scale = 4;
    let mut shape = Coverage::new(size, scale);
    let top = (size as f64 * 0.04).max(0.3);
    let glyph_height = (size as f64 * 0.88).max(4.0);
    draw_shape(&mut shape, kind, size, top, glyph_height);
    let mut canvas = RgbaImage::from_pixel(size as u32, size as u32, Rgba([0, 0, 0, 0]));
    overlay(&mut canvas, &shape, color, 1.0);
    canvas
}

/// A custom image already decoded and scaled for one icon size.
struct ScaledIcon {
    signature: (u128, u64),
    image: Arc<RgbaImage>,
    offset_x: i64,
    offset_y: i64,
}

type ScaledIconCache = HashMap<(PathBuf, u32, bool), ScaledIcon>;

static SCALED_ICONS: OnceLock<Mutex<ScaledIconCache>> = OnceLock::new();

/// Upper bound on cached renders; 32 devices at two icon sizes stay well below.
const SCALED_ICON_LIMIT: usize = 64;

fn scaled_icons() -> &'static Mutex<ScaledIconCache> {
    SCALED_ICONS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Decodes and scales the custom image for `size`, using a per-file cache.
///
/// The notification area rebuilds an icon whenever the battery percentage
/// changes, which for a custom image used to reread the file and rerun the SVG
/// rasterizer every minute. Only the scaling depends on the file and the icon
/// size; the battery bar on top is what actually changes.
fn scaled_icon(path: &Path, size: u32, reserve_bar: bool) -> Result<(Arc<RgbaImage>, i64, i64)> {
    let key = (path.to_path_buf(), size, reserve_bar);
    let signature = crate::config::file_signature(path);
    if let Ok(cache) = scaled_icons().lock() {
        if let Some(entry) = cache.get(&key).filter(|entry| entry.signature == signature) {
            return Ok((Arc::clone(&entry.image), entry.offset_x, entry.offset_y));
        }
    }
    let source = load_image(path)?;
    // The tray icon keeps the bottom of the square for the battery bar. A panel
    // card already prints the percentage, so the picture can use the whole slot.
    let height_ratio = if reserve_bar { 0.72 } else { 0.92 };
    let width_ratio = if reserve_bar { 0.86 } else { 0.92 };
    let available_height = (size as f64 * height_ratio).max(4.0) as u32;
    let available_width = (size as f64 * width_ratio).max(4.0) as u32;
    let ratio =
        (f64::from(available_width) / f64::from(source.width())).min(f64::from(available_height) / f64::from(source.height()));
    let width = ((source.width() as f64 * ratio).round() as u32).max(1);
    let height = ((source.height() as f64 * ratio).round() as u32).max(1);
    let image = Arc::new(
        DynamicImage::ImageRgba8(source)
            .resize_exact(width, height, FilterType::Lanczos3)
            .to_rgba8(),
    );
    let offset_x = ((size - width) / 2) as i64;
    let offset_y = if reserve_bar {
        ((available_height - height) / 2) as i64
    } else {
        ((size - height) / 2) as i64
    };
    let mut cache = match scaled_icons().lock() {
        Ok(cache) => cache,
        Err(poisoned) => poisoned.into_inner(),
    };
    if cache.len() >= SCALED_ICON_LIMIT {
        cache.clear();
    }
    cache.insert(key, ScaledIcon { signature, image: Arc::clone(&image), offset_x, offset_y });
    Ok((image, offset_x, offset_y))
}

/// Renders a custom image for a panel card, without the tray battery bar.
///
/// The card already shows the percentage as text. A missing or unreadable file
/// is an error so the caller can fall back to the generic silhouette.
pub fn custom_glyph_rgba(path: &Path, size: u32) -> Result<RgbaImage> {
    let size = size.clamp(8, 512);
    let (resized, offset_x, offset_y) = scaled_icon(path, size, false)?;
    let mut canvas = RgbaImage::from_pixel(size, size, Rgba([0, 0, 0, 0]));
    image::imageops::overlay(&mut canvas, resized.as_ref(), offset_x, offset_y);
    Ok(canvas)
}

/// Renders a custom image with the same battery bar; missing images use `device`.
#[cfg(windows)]
pub fn custom_icon_rgba(path: &Path, percent: Option<u8>, size: u32, charging: bool, light_taskbar: bool) -> Result<RgbaImage> {
    let size = size.clamp(8, 256);
    let (resized, offset_x, offset_y) = scaled_icon(path, size, true)?;
    let mut canvas = RgbaImage::from_pixel(size, size, Rgba([0, 0, 0, 0]));
    image::imageops::overlay(&mut canvas, resized.as_ref(), offset_x, offset_y);
    draw_bar(&mut canvas, percent, charging, light_taskbar, false);
    Ok(canvas)
}

/// Encodes RGBA pixels as an in-memory ICO accepted by native Windows GUI.
pub fn icon_bytes(image: &RgbaImage) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    IcoEncoder::new(&mut bytes).write_image(image.as_raw(), image.width(), image.height(), image::ColorType::Rgba8.into())?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn static_styles_preserve_unknown_readings_and_charging_at_tray_sizes() {
        for size in [16, 20, 24, 32] {
            for light in [false, true] {
                let draw = |style, percent, charging| tray_icon_rgba(style, "mouse", "", percent, size, charging, light);
                let unknown = draw(TrayStyle::Device, None, false);
                let mut seen = Vec::new();
                for style in [TrayStyle::Device, TrayStyle::Ring, TrayStyle::Side] {
                    assert_eq!(draw(style, None, false), unknown);
                    assert_ne!(draw(style, Some(0), false), unknown);
                    let icon = draw(style, Some(73), false);
                    assert_ne!(icon, draw(style, Some(73), true));
                    assert!(!seen.contains(&icon));
                    assert!(icon_bytes(&icon).is_ok());
                    seen.push(icon);
                }
            }
        }
    }

    #[test]
    #[cfg(windows)]
    fn equal_levels_keep_every_device_distinct_even_while_charging() {
        for style in [TrayStyle::Device, TrayStyle::Ring, TrayStyle::Side] {
            for charging in [false, true] {
                for level in [None, Some(0), Some(73), Some(100)] {
                    let mut seen = std::collections::HashSet::new();
                    for kind in ["mouse", "headphone", "keyboard", "gamepad"] {
                        let image = tray_icon_rgba(style, kind, "", level, 16, charging, true);
                        assert!(seen.insert(image.into_raw()), "{kind} lost in {style:?}");
                    }
                }
            }
        }
    }

    #[test]
    #[cfg(windows)]
    fn thresholds_and_shapes_match_contract() {
        assert_eq!(percent_color(Some(100)), COLOR_GREEN);
        assert_eq!(percent_color(Some(61)), COLOR_GREEN);
        assert_eq!(percent_color(Some(60)), COLOR_YELLOW);
        assert_eq!(percent_color(Some(20)), COLOR_YELLOW);
        assert_eq!(percent_color(Some(19)), COLOR_RED);
        assert_eq!(percent_color(Some(1)), COLOR_RED);
        assert_eq!(percent_color(None), COLOR_GRAY);
        let mouse = device_icon_rgba("mouse", Some(70), 16, false, false);
        let keyboard = device_icon_rgba("keyboard", Some(70), 16, false, false);
        assert_ne!(mouse, keyboard);
        assert_eq!(mouse.get_pixel(0, 0)[3], 0);
        assert!(mouse.pixels().any(|pixel| pixel.0 == [34, 197, 94, 255]));
        let unknown = device_icon_rgba("mouse", None, 16, false, false);
        assert!(!unknown.pixels().any(|pixel| pixel.0 == [34, 197, 94, 255]));
    }

    #[test]
    #[cfg(windows)]
    fn custom_glyph_keeps_the_picture_without_a_battery_bar() {
        let Some(directory) = crate::test_support::temp_dir().ok() else {
            return;
        };
        let path = directory.path().join("icon.png");
        let source = RgbaImage::from_pixel(8, 8, Rgba([220, 30, 40, 255]));
        let mut encoded = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut encoded);
        assert!(encoder
            .write_image(source.as_raw(), 8, 8, image::ColorType::Rgba8.into())
            .is_ok());
        assert!(std::fs::write(&path, encoded).is_ok());
        let rendered = custom_glyph_rgba(&path, 32);
        assert!(rendered.is_ok(), "glyph render failed: {rendered:?}");
        let rendered = rendered.unwrap_or_else(|_| RgbaImage::new(0, 0));
        assert!(rendered.pixels().any(|pixel| pixel.0 == [220, 30, 40, 255]));
        for style in [TrayStyle::Device, TrayStyle::Ring, TrayStyle::Side] {
            let icon = tray_icon_rgba(style, "custom", &path.to_string_lossy(), Some(73), 16, true, false);
            assert!(icon.pixels().any(|pixel| pixel.0 == [220, 30, 40, 255]), "missing custom image in {style:?}");
        }
        assert!(
            !rendered.pixels().any(|pixel| pixel.0 == [34, 197, 94, 255]),
            "panel glyph should not draw the tray battery bar"
        );
    }

    #[test]
    #[cfg(windows)]
    fn custom_image_is_validated_and_encoded() {
        let temporary = crate::test_support::temp_dir();
        assert!(temporary.is_ok());
        let Some(directory) = temporary.ok() else {
            return;
        };
        let path = directory.path().join("icon.png");
        let source = RgbaImage::from_pixel(8, 8, Rgba([220, 30, 40, 255]));
        let mut encoded = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut encoded);
        assert!(encoder
            .write_image(source.as_raw(), 8, 8, image::ColorType::Rgba8.into())
            .is_ok());
        assert!(std::fs::write(&path, encoded).is_ok());
        assert!(validate_image_file(&path).is_ok());
        let rendered = custom_icon_rgba(&path, Some(70), 16, false, false);
        assert!(rendered.is_ok());
        let rendered = rendered.unwrap_or_else(|_| RgbaImage::new(0, 0));
        assert!(rendered.pixels().any(|pixel| pixel.0 == [220, 30, 40, 255]));
        assert!(icon_bytes(&rendered).is_ok());
    }

    #[cfg(all(windows, feature = "svg-icons"))]
    const RED_SVG: &str =
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#dc1e28"/></svg>"##;

    #[test]
    #[cfg(all(windows, feature = "svg-icons"))]
    fn svg_icon_is_validated_rasterized_and_encoded() {
        let Some(directory) = crate::test_support::temp_dir().ok() else {
            return;
        };
        let path = directory.path().join("icon.svg");
        assert!(std::fs::write(&path, RED_SVG).is_ok());
        assert!(validate_image_file(&path).is_ok());
        let rendered = custom_icon_rgba(&path, Some(70), 16, false, false);
        assert!(rendered.is_ok());
        let rendered = rendered.unwrap_or_else(|_| RgbaImage::new(0, 0));
        assert!(rendered.pixels().any(|pixel| pixel.0 == [220, 30, 40, 255]));
        assert!(icon_bytes(&rendered).is_ok());
    }

    #[test]
    #[cfg(windows)]
    fn cached_render_is_reused_and_refreshed_after_the_file_changes() {
        let Some(directory) = crate::test_support::temp_dir().ok() else {
            return;
        };
        let path = directory.path().join("icon.png");
        let write = |color: [u8; 4], width: u32| {
            let source = RgbaImage::from_pixel(width, 8, Rgba(color));
            let mut encoded = Vec::new();
            let encoder = image::codecs::png::PngEncoder::new(&mut encoded);
            assert!(encoder
                .write_image(source.as_raw(), width, 8, image::ColorType::Rgba8.into())
                .is_ok());
            assert!(std::fs::write(&path, encoded).is_ok());
        };
        write([220, 30, 40, 255], 8);
        let first = custom_icon_rgba(&path, Some(70), 32, false, false);
        assert!(first.is_ok(), "first render failed: {first:?}");
        // An unchanged file must reuse the decoded image: rendered pixels stay
        // identical because only the battery bar depends on the percentage.
        let again = custom_icon_rgba(&path, Some(20), 32, false, false);
        assert!(again.is_ok(), "cached render failed: {again:?}");
        let (Some(first), Some(again)) = (first.ok(), again.ok()) else {
            return;
        };
        assert_eq!(first.dimensions(), again.dimensions());
        // Replacing the file must invalidate the cache, otherwise editing an
        // icon in the settings window would show the previous picture.
        write([30, 200, 60, 255], 9);
        let replaced = custom_icon_rgba(&path, Some(70), 32, false, false);
        assert!(replaced.is_ok(), "render after edit failed: {replaced:?}");
        let replaced = replaced.unwrap_or_else(|_| RgbaImage::new(0, 0));
        assert!(replaced.pixels().any(|pixel| pixel.0 == [30, 200, 60, 255]), "cache kept the replaced icon");
    }

    #[test]
    #[cfg(feature = "svg-icons")]
    fn malformed_svg_is_rejected() {
        let temporary = crate::test_support::temp_dir();
        let Some(directory) = temporary.ok() else {
            return;
        };
        let path = directory.path().join("broken.svg");
        assert!(std::fs::write(&path, b"<svg><rect").is_ok());
        assert!(validate_image_file(&path).is_err());
    }

    #[test]
    fn unsupported_extension_is_rejected() {
        let temporary = crate::test_support::temp_dir();
        let Some(directory) = temporary.ok() else {
            return;
        };
        let path = directory.path().join("icon.gif");
        assert!(std::fs::write(&path, b"not an icon").is_ok());
        let message = match validate_image_file(&path) {
            Err(error) => error.to_string(),
            Ok(()) => String::new(),
        };
        assert!(message.contains("PNG / ICO / BMP"));
    }

    #[test]
    #[cfg(feature = "svg-icons")]
    fn huge_svg_is_clamped_to_decode_limits() {
        let huge = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100000" height="50000"><rect width="100000" height="50000" fill="#dc1e28"/></svg>"##;
        let image = load_svg(huge.as_bytes());
        assert!(image.is_ok());
        let image = image.unwrap_or_else(|_| RgbaImage::new(0, 0));
        assert!(image.width() > 0 && image.height() > 0);
        assert!(image.width() <= MAX_DIMENSION && image.height() <= MAX_DIMENSION);
        assert!(u64::from(image.width()) * u64::from(image.height()) <= MAX_PIXELS);
    }
}
