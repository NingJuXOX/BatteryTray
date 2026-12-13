//! Direct2D helpers. Brushes are cached per target; drop them when the target is rebuilt.

use crate::geom::Rect;
use crate::interact::Glyph;
use crate::theme::{Palette, CARD_RADIUS, CONTROL_RADIUS};
use std::cell::{Cell, RefCell};
use std::time::Instant;
use windows::core::PCWSTR;
use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1HwndRenderTarget, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_CLUSTER_METRICS,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_HIT_TEST_METRICS, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_CHARACTER,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

thread_local! {
    static BRUSHES: RefCell<Vec<(u32, ID2D1SolidColorBrush)>> = const { RefCell::new(Vec::new()) };
    static WIDE: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
    static WRITE: RefCell<Option<IDWriteFactory>> = const { RefCell::new(None) };
    static BODY: RefCell<Option<IDWriteTextFormat>> = const { RefCell::new(None) };
    static AREA: RefCell<Option<IDWriteTextFormat>> = const { RefCell::new(None) };
    static LAYOUTS: RefCell<Vec<CachedLayout>> = const { RefCell::new(Vec::new()) };
    static METER: Cell<bool> = const { Cell::new(false) };
    static TEXT_NS: Cell<u64> = const { Cell::new(0) };
    static SHADOW_NS: Cell<u64> = const { Cell::new(0) };
    static BODY_NS: Cell<u64> = const { Cell::new(0) };
    static IMAGES: RefCell<Vec<CachedImage>> = const { RefCell::new(Vec::new()) };
}

struct CachedImage {
    /// Caller-supplied identity for the pixels; see `image`. The path itself is
    /// not kept, so drawing a device icon costs no allocation.
    key: u64,
    width: u32,
    height: u32,
    bitmap: ID2D1Bitmap,
}

struct CachedLayout {
    text: String,
    /// Hash of `text`; format and size are compared separately.
    hash: u64,
    format: isize,
    width: u32,
    height: u32,
    layout: IDWriteTextLayout,
}

/// Number of images and text layouts kept between frames. Both caps are small
/// on purpose: a page shows a handful of art and a few dozen strings.
const IMAGE_CACHE: usize = 24;
const LAYOUT_CACHE: usize = 256;

/// FNV-1a over the bytes, seeded so different call sites do not collide.
fn fnv1a(bytes: &[u8], seed: u64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325 ^ seed;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// How many of the oldest entries to drop before inserting one more. Dropping
/// half keeps the working set alive; clearing the whole cache rebuilt every
/// string on the very next frame and made the frame time spike.
fn evict_before_insert(len: usize, cap: usize) -> usize {
    if len >= cap {
        (cap / 2).max(1)
    } else {
        0
    }
}

pub(crate) fn meter_set(on: bool) {
    METER.with(|slot| slot.set(on));
}

pub(crate) fn meter_reset() {
    TEXT_NS.with(|slot| slot.set(0));
    SHADOW_NS.with(|slot| slot.set(0));
    BODY_NS.with(|slot| slot.set(0));
}

pub(crate) fn meter_stamp() -> Option<Instant> {
    METER.with(|slot| {
        if slot.get() {
            Some(Instant::now())
        } else {
            None
        }
    })
}

pub(crate) fn meter_add_body(start: Option<Instant>) {
    let Some(start) = start else {
        return;
    };
    BODY_NS.with(|slot| slot.set(slot.get().saturating_add(elapsed_ns(start))));
}

pub(crate) fn meter_parts() -> (u64, u64, u64) {
    (
        TEXT_NS.with(|slot| slot.get()),
        SHADOW_NS.with(|slot| slot.get()),
        BODY_NS.with(|slot| slot.get()),
    )
}

fn elapsed_ns(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn meter_add(slot: &Cell<u64>, start: Instant) {
    slot.set(slot.get().saturating_add(elapsed_ns(start)));
}

pub fn drop_brushes() {
    BRUSHES.with(|slot| slot.borrow_mut().clear());
    IMAGES.with(|slot| slot.borrow_mut().clear());
    crate::tray_icon::drop_bitmaps();
}

/// Draws a straight RGBA image. The bitmap is cached by `key`, a caller-computed
/// identity such as a hash of the icon path; pass empty pixels on later frames.
/// Returns false when the key is missing and no pixels were given.
pub fn image(
    target: &ID2D1HwndRenderTarget,
    key: u64,
    rgba: &[u8],
    width: u32,
    height: u32,
    dest: Rect,
    opacity: f32,
) -> bool {
    if dest.w < 1.0 || dest.h < 1.0 || opacity <= 0.01 {
        return false;
    }
    let cached = IMAGES.with(|slot| find_image(&slot.borrow(), key));
    let bitmap = match cached {
        Some(bitmap) => bitmap,
        None => {
            let Some(bitmap) = create_image(target, key, rgba, width, height) else {
                return false;
            };
            bitmap
        }
    };
    let dest = rect_f(dest);
    // SAFETY: the bitmap was created on this render target and outlives the call.
    unsafe {
        target.DrawBitmap(
            &bitmap,
            Some(&dest),
            opacity,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
    }
    true
}

fn find_image(images: &[CachedImage], key: u64) -> Option<ID2D1Bitmap> {
    images
        .iter()
        .find(|item| item.key == key)
        .map(|item| item.bitmap.clone())
}

fn create_image(
    target: &ID2D1HwndRenderTarget,
    key: u64,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Option<ID2D1Bitmap> {
    let pixels = premultiply(rgba, width, height);
    if pixels.is_empty() {
        return None;
    }
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    let size = D2D_SIZE_U { width, height };
    // SAFETY: pixels outlive the call. Pitch is four bytes per pixel.
    let created =
        unsafe { target.CreateBitmap(size, Some(pixels.as_ptr().cast()), width * 4, &props) };
    let bitmap = created.ok()?;
    IMAGES.with(|slot| {
        let mut images = slot.borrow_mut();
        let drop_count = evict_before_insert(images.len(), IMAGE_CACHE);
        images.drain(..drop_count);
        images.push(CachedImage {
            key,
            width,
            height,
            bitmap: bitmap.clone(),
        });
    });
    Some(bitmap)
}

/// Pixel size of a cached image, so a later frame can fit it without stretching.
pub fn image_size(key: u64) -> Option<(u32, u32)> {
    IMAGES.with(|slot| {
        slot.borrow()
            .iter()
            .find(|item| item.key == key)
            .map(|item| (item.width, item.height))
    })
}

fn premultiply(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let count = (width as usize).saturating_mul(height as usize);
    if width == 0 || height == 0 || rgba.len() < count * 4 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count * 4);
    for pixel in rgba[..count * 4].chunks_exact(4) {
        let weight = u32::from(pixel[3]);
        out.push(((u32::from(pixel[2]) * weight) / 255) as u8);
        out.push(((u32::from(pixel[1]) * weight) / 255) as u8);
        out.push(((u32::from(pixel[0]) * weight) / 255) as u8);
        out.push(pixel[3]);
    }
    out
}

pub struct Fonts {
    pub title: IDWriteTextFormat,
    pub section: IDWriteTextFormat,
    pub body: IDWriteTextFormat,
    pub body_center: IDWriteTextFormat,
    pub control: IDWriteTextFormat,
    pub caption: IDWriteTextFormat,
    pub caption_center: IDWriteTextFormat,
    pub percent: IDWriteTextFormat,
    pub icon: IDWriteTextFormat,
    pub area: IDWriteTextFormat,
}

impl Fonts {
    pub fn open(write: &IDWriteFactory) -> windows::core::Result<Self> {
        WRITE.with(|slot| *slot.borrow_mut() = Some(write.clone()));
        Ok(Self {
            title: text_format(write, 22.0, true, false, false)?,
            section: text_format(write, 13.0, true, false, false)?,
            body: {
                let body = text_format(write, 14.0, false, false, false)?;
                BODY.with(|slot| *slot.borrow_mut() = Some(body.clone()));
                body
            },
            body_center: text_format(write, 14.0, false, true, false)?,
            control: text_format(write, 14.0, true, true, false)?,
            caption: text_format(write, 12.0, false, false, false)?,
            caption_center: text_format(write, 12.0, false, true, false)?,
            percent: text_format(write, 22.0, true, true, false)?,
            icon: icon_format(write, 16.0)?,
            area: {
                let area = text_format(write, 16.0, false, false, true)?;
                // SAFETY: sets a property on a text format this module created.
                unsafe { area.SetWordWrapping(DWRITE_WORD_WRAPPING_CHARACTER)? };
                AREA.with(|slot| *slot.borrow_mut() = Some(area.clone()));
                area
            },
        })
    }
}

fn icon_format(write: &IDWriteFactory, size: f32) -> windows::core::Result<IDWriteTextFormat> {
    let family = wide("Segoe Fluent Icons");
    let locale = wide("en-us");
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let format = unsafe {
        write.CreateTextFormat(
            PCWSTR(family.as_ptr()),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            PCWSTR(locale.as_ptr()),
        )?
    };
    // SAFETY: the format was just created and is not shared yet.
    unsafe {
        format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
    }
    Ok(format)
}

fn text_format(
    write: &IDWriteFactory,
    size: f32,
    strong: bool,
    center: bool,
    top: bool,
) -> windows::core::Result<IDWriteTextFormat> {
    let family = wide("Microsoft YaHei UI");
    let locale = wide("zh-cn");
    let weight = if strong {
        DWRITE_FONT_WEIGHT_SEMI_BOLD
    } else {
        DWRITE_FONT_WEIGHT_NORMAL
    };
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let format = unsafe {
        write.CreateTextFormat(
            PCWSTR(family.as_ptr()),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            PCWSTR(locale.as_ptr()),
        )?
    };
    let align = if center {
        DWRITE_TEXT_ALIGNMENT_CENTER
    } else {
        DWRITE_TEXT_ALIGNMENT_LEADING
    };
    let paragraph = if top {
        DWRITE_PARAGRAPH_ALIGNMENT_NEAR
    } else {
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER
    };
    // SAFETY: the format was just created and is not shared yet.
    unsafe {
        format.SetTextAlignment(align)?;
        format.SetParagraphAlignment(paragraph)?;
    }
    Ok(format)
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn rect_f(rect: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.x,
        top: rect.y,
        right: rect.x + rect.w,
        bottom: rect.y + rect.h,
    }
}

fn color_f(rgb: [u8; 3], alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(rgb[0]) / 255.0,
        g: f32::from(rgb[1]) / 255.0,
        b: f32::from(rgb[2]) / 255.0,
        a: alpha,
    }
}

fn brush(target: &ID2D1HwndRenderTarget, rgb: [u8; 3], alpha: f32) -> Option<ID2D1SolidColorBrush> {
    let step = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    if step == 0 {
        return None;
    }
    let key =
        (u32::from(rgb[0]) << 24) | (u32::from(rgb[1]) << 16) | (u32::from(rgb[2]) << 8) | step;
    if let Some(found) = BRUSHES.with(|slot| {
        slot.borrow()
            .iter()
            .find(|(other, _)| *other == key)
            .map(|(_, brush)| brush.clone())
    }) {
        return Some(found);
    }
    let color = color_f(rgb, step as f32 / 255.0);
    // SAFETY: color is a local and outlives the call. The brush is reference-counted.
    let brush = unsafe { target.CreateSolidColorBrush(&color, None) }.ok()?;
    BRUSHES.with(|slot| {
        let mut cache = slot.borrow_mut();
        if cache.len() >= 160 {
            cache.clear();
        }
        cache.push((key, brush.clone()));
    });
    Some(brush)
}

pub fn clear(target: &ID2D1HwndRenderTarget, rgb: [u8; 3]) {
    let color = color_f(rgb, 1.0);
    // SAFETY: Clear only writes this target's back buffer.
    unsafe { target.Clear(Some(&color)) };
}

pub fn fill(target: &ID2D1HwndRenderTarget, rect: Rect, radius: f32, rgb: [u8; 3], alpha: f32) {
    let Some(paint) = brush(target, rgb, alpha) else {
        return;
    };
    if radius <= 0.5 {
        let area = rect_f(rect);
        // SAFETY: the brush belongs to this target and outlives the call.
        unsafe { target.FillRectangle(&area, &paint) };
        return;
    }
    let rounded = D2D1_ROUNDED_RECT {
        rect: rect_f(rect),
        radiusX: radius,
        radiusY: radius,
    };
    // SAFETY: the brush belongs to this target and outlives the call.
    unsafe { target.FillRoundedRectangle(&rounded, &paint) };
}

pub fn stroke(
    target: &ID2D1HwndRenderTarget,
    rect: Rect,
    radius: f32,
    rgb: [u8; 3],
    alpha: f32,
    width: f32,
) {
    let Some(paint) = brush(target, rgb, alpha) else {
        return;
    };
    let rounded = D2D1_ROUNDED_RECT {
        rect: rect_f(rect),
        radiusX: radius,
        radiusY: radius,
    };
    // SAFETY: the brush belongs to this target and outlives the call.
    unsafe { target.DrawRoundedRectangle(&rounded, &paint, width, None) };
}

pub fn ellipse(
    target: &ID2D1HwndRenderTarget,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    rgb: [u8; 3],
    alpha: f32,
) {
    if rx <= 0.0 || ry <= 0.0 {
        return;
    }
    let Some(paint) = brush(target, rgb, alpha) else {
        return;
    };
    let shape = D2D1_ELLIPSE {
        point: D2D_POINT_2F { x: cx, y: cy },
        radiusX: rx,
        radiusY: ry,
    };
    // SAFETY: the brush belongs to this target and outlives the call.
    unsafe { target.FillEllipse(&shape, &paint) };
}

// A segment needs two points, a colour, an alpha and a width; grouping the
// geometry into extra types only hides the coordinates at every call site.
#[allow(clippy::too_many_arguments)]
pub fn line(
    target: &ID2D1HwndRenderTarget,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    rgb: [u8; 3],
    alpha: f32,
    width: f32,
) {
    let Some(paint) = brush(target, rgb, alpha) else {
        return;
    };
    // SAFETY: the brush belongs to this target and outlives the call.
    unsafe {
        target.DrawLine(
            D2D_POINT_2F { x: x0, y: y0 },
            D2D_POINT_2F { x: x1, y: y1 },
            &paint,
            width,
            None,
        );
    }
}

pub fn text(
    target: &ID2D1HwndRenderTarget,
    format: &IDWriteTextFormat,
    value: &str,
    rect: Rect,
    rgb: [u8; 3],
    alpha: f32,
) {
    if value.is_empty() || alpha <= 0.01 {
        return;
    }
    let Some(paint) = brush(target, rgb, alpha) else {
        return;
    };
    let stamp = meter_stamp();
    if let Some(layout) = cached_layout(format, value, rect.w, rect.h) {
        // SAFETY: the layout was created from the process factory. The brush belongs to this target.
        unsafe {
            target.DrawTextLayout(
                D2D_POINT_2F {
                    x: rect.x,
                    y: rect.y,
                },
                &layout,
                &paint,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
    } else {
        let layout = rect_f(rect);
        WIDE.with(|slot| {
            let mut chars = slot.borrow_mut();
            chars.clear();
            chars.extend(value.encode_utf16());
            // SAFETY: the buffer and layout outlive the call; the brush belongs to this target.
            unsafe {
                target.DrawText(
                    &chars,
                    format,
                    &layout,
                    &paint,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        });
    }
    if let Some(start) = stamp {
        TEXT_NS.with(|slot| meter_add(slot, start));
    }
}

/// Seed that keeps layout hashes apart from image hashes.
const LAYOUT_SEED: u64 = 0x9e37_79b9;

fn cached_layout(
    format: &IDWriteTextFormat,
    value: &str,
    width: f32,
    height: f32,
) -> Option<IDWriteTextLayout> {
    if width < 1.0 || height < 1.0 {
        return None;
    }
    let format_key = windows::core::Interface::as_raw(format) as isize;
    let width_key = width.to_bits();
    let height_key = height.to_bits();
    let hash = fnv1a(value.as_bytes(), LAYOUT_SEED);
    let found = LAYOUTS.with(|slot| {
        slot.borrow()
            .iter()
            .find(|item| {
                item.hash == hash
                    && item.format == format_key
                    && item.width == width_key
                    && item.height == height_key
                    && item.text == value
            })
            .map(|item| item.layout.clone())
    });
    if let Some(found) = found {
        return Some(found);
    }
    let write = WRITE.with(|slot| slot.borrow().clone())?;
    let chars: Vec<u16> = value.encode_utf16().collect();
    // SAFETY: chars and the format outlive the call. The layout is reference-counted.
    let layout = unsafe { write.CreateTextLayout(&chars, format, width, height) }.ok()?;
    LAYOUTS.with(|slot| {
        let mut cache = slot.borrow_mut();
        let drop_count = evict_before_insert(cache.len(), LAYOUT_CACHE);
        if drop_count > 0 {
            // Drop the oldest entries instead of the whole table: the page keeps
            // redrawing the same labels every frame.
            cache.drain(..drop_count);
        }
        cache.push(CachedLayout {
            text: value.to_owned(),
            hash,
            format: format_key,
            width: width_key,
            height: height_key,
            layout: layout.clone(),
        });
    });
    Some(layout)
}

fn body_format() -> Option<IDWriteTextFormat> {
    BODY.with(|slot| slot.borrow().clone())
}

fn utf16_index(value: &str, index: usize) -> u32 {
    value
        .chars()
        .take(index)
        .map(|ch| ch.len_utf16() as u32)
        .sum()
}

fn char_index_at(value: &str, utf16: usize) -> usize {
    let mut units = 0usize;
    for (index, ch) in value.chars().enumerate() {
        if units >= utf16 {
            return index;
        }
        units += ch.len_utf16();
    }
    value.chars().count()
}

/// Width of the first `index` characters in the body font. Falls back to a rough estimate.
pub fn text_prefix_width(value: &str, index: usize) -> f32 {
    if index == 0 || value.is_empty() {
        return 0.0;
    }
    let Some(format) = body_format() else {
        return estimate_width(value, index);
    };
    let Some(layout) = cached_layout(&format, value, 2048.0, 48.0) else {
        return estimate_width(value, index);
    };
    let count = value.encode_utf16().count();
    let mut clusters = vec![DWRITE_CLUSTER_METRICS::default(); count.max(1)];
    let mut actual = 0u32;
    // SAFETY: writes into a buffer sized to the text and reports how many entries were filled.
    let measured = unsafe { layout.GetClusterMetrics(Some(&mut clusters), &mut actual) };
    if measured.is_err() {
        return estimate_width(value, index);
    }
    let target = utf16_index(value, index);
    let mut units = 0u32;
    let mut width = 0.0f32;
    for cluster in clusters.iter().take(actual as usize) {
        if units >= target {
            break;
        }
        let next = units + u32::from(cluster.length);
        if next > target && cluster.length > 0 {
            let part = (target - units) as f32 / f32::from(cluster.length);
            width += cluster.width * part;
            break;
        }
        width += cluster.width;
        units = next;
    }
    width
}

/// Character index under a body-font x, measured from the start of the text.
pub fn text_hit_index(value: &str, x: f32) -> Option<usize> {
    if value.is_empty() || x <= 0.0 {
        return Some(0);
    }
    let format = body_format()?;
    let layout = cached_layout(&format, value, 2048.0, 48.0)?;
    let mut trailing = BOOL(0);
    let mut inside = BOOL(0);
    let mut metrics = DWRITE_HIT_TEST_METRICS::default();
    // SAFETY: queries the layout; every out-parameter is an initialised local.
    unsafe { layout.HitTestPoint(x, 8.0, &mut trailing, &mut inside, &mut metrics) }.ok()?;
    let mut utf16 = metrics.textPosition as usize;
    if trailing.as_bool() {
        utf16 += metrics.length as usize;
    }
    Some(char_index_at(value, utf16))
}

fn area_format() -> Option<IDWriteTextFormat> {
    AREA.with(|slot| slot.borrow().clone())
}

fn area_layout(value: &str, width: f32) -> Option<IDWriteTextLayout> {
    let format = area_format()?;
    cached_layout(&format, value, width.max(8.0), 16000.0)
}

/// Wrapped height of a text area, in the 16px area font.
pub fn area_height(value: &str, width: f32) -> f32 {
    let Some(layout) = area_layout(value, width) else {
        return 22.0;
    };
    let mut metrics = DWRITE_TEXT_METRICS::default();
    // SAFETY: writes into an initialised local structure of this frame.
    if unsafe { layout.GetMetrics(&mut metrics) }.is_err() {
        return 22.0;
    }
    metrics.height.max(22.0)
}

/// Draw wrapped area text with the same layout the caret and hit test use.
pub fn draw_area(
    target: &ID2D1HwndRenderTarget,
    value: &str,
    x: f32,
    y: f32,
    width: f32,
    rgb: [u8; 3],
    alpha: f32,
) {
    if value.is_empty() || alpha <= 0.01 {
        return;
    }
    let Some(layout) = area_layout(value, width) else {
        return;
    };
    let Some(paint) = brush(target, rgb, alpha) else {
        return;
    };
    // SAFETY: the layout comes from the process factory. The brush belongs to this target.
    unsafe {
        target.DrawTextLayout(
            D2D_POINT_2F { x, y },
            &layout,
            &paint,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
    }
}

/// Caret point inside a wrapped text area, before scroll.
pub fn area_caret(value: &str, width: f32, index: usize) -> (f32, f32) {
    if value.is_empty() || index == 0 {
        return (0.0, 0.0);
    }
    let Some(layout) = area_layout(value, width) else {
        return (0.0, 0.0);
    };
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    let mut metrics = DWRITE_HIT_TEST_METRICS::default();
    let position = utf16_index(value, index);
    // SAFETY: writes into initialised locals of this frame.
    if unsafe { layout.HitTestTextPosition(position, false, &mut x, &mut y, &mut metrics) }.is_err()
    {
        return (0.0, 0.0);
    }
    (x, y)
}

/// Character index under a point in a wrapped text area, before scroll.
pub fn area_hit(value: &str, width: f32, x: f32, y: f32) -> usize {
    if value.is_empty() {
        return 0;
    }
    let Some(layout) = area_layout(value, width) else {
        return 0;
    };
    let mut trailing = BOOL(0);
    let mut inside = BOOL(0);
    let mut metrics = DWRITE_HIT_TEST_METRICS::default();
    // SAFETY: queries the layout; every out-parameter is an initialised local.
    if unsafe { layout.HitTestPoint(x, y.max(0.0), &mut trailing, &mut inside, &mut metrics) }
        .is_err()
    {
        return 0;
    }
    let mut utf16 = metrics.textPosition as usize;
    if trailing.as_bool() {
        utf16 += metrics.length as usize;
    }
    char_index_at(value, utf16)
}

fn estimate_width(value: &str, index: usize) -> f32 {
    value
        .chars()
        .take(index)
        .map(|ch| if ch.is_ascii() { 7.2 } else { 13.0 })
        .sum()
}

pub fn clip_push(target: &ID2D1HwndRenderTarget, rect: Rect) {
    let area = rect_f(rect);
    // SAFETY: paired with clip_pop on the same target in the same frame.
    unsafe { target.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED) };
}

pub fn clip_push_smooth(target: &ID2D1HwndRenderTarget, rect: Rect) {
    let area = rect_f(rect);
    // SAFETY: paired with clip_pop on the same target in the same frame.
    unsafe { target.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
}

pub fn clip_pop(target: &ID2D1HwndRenderTarget) {
    // SAFETY: balances the matching clip_push.
    unsafe { target.PopAxisAlignedClip() };
}

/// Page-colored veil. `hi` at the top, `lo` at the bottom, eased so the middle is not a ramp.
pub fn fade_mask(
    target: &ID2D1HwndRenderTarget,
    width: f32,
    height: f32,
    rgb: [u8; 3],
    hi: f32,
    lo: f32,
) {
    if width < 1.0 || height < 1.0 {
        return;
    }
    let hi = hi.clamp(0.0, 1.0);
    let lo = lo.clamp(0.0, 1.0);
    // Smootherstep, sampled densely. Direct2D ramps linearly between stops,
    // so a handful of stops still reads as a straight fade.
    let mut stops = [D2D1_GRADIENT_STOP {
        position: 0.0,
        color: color_f(rgb, hi),
    }; 13];
    for (index, stop) in stops.iter_mut().enumerate() {
        let t = index as f32 / 12.0;
        let eased = {
            let t2 = t * t;
            let t3 = t2 * t;
            t3 * (t * (t * 6.0 - 15.0) + 10.0)
        };
        *stop = D2D1_GRADIENT_STOP {
            position: t,
            color: color_f(rgb, hi + (lo - hi) * eased),
        };
    }
    // SAFETY: stops outlive the collection, and the brush is used before it drops.
    let collection = unsafe {
        target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
    };
    let Ok(collection) = collection else {
        return;
    };
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        startPoint: D2D_POINT_2F { x: 0.0, y: 0.0 },
        endPoint: D2D_POINT_2F { x: 0.0, y: height },
    };
    // SAFETY: collection belongs to this target. None skips the optional brush transform.
    let brush = unsafe { target.CreateLinearGradientBrush(&props, None, &collection) };
    let Ok(brush) = brush else {
        return;
    };
    let area = D2D_RECT_F {
        left: 0.0,
        top: 0.0,
        right: width,
        bottom: height,
    };
    // SAFETY: brush is a brush on this target, and the rect is finite.
    unsafe { target.FillRectangle(&area, &brush) };
}

/// Drop shadow under a full-width bar. `length` is how far it falls, in dips.
pub fn bar_shadow(target: &ID2D1HwndRenderTarget, width: f32, y: f32, length: f32, rgb: [u8; 3]) {
    if width < 1.0 || length < 1.0 {
        return;
    }
    let stamp = meter_stamp();
    // High at the seam, still covering content halfway, gone at the end.
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: color_f(rgb, 0.72),
        },
        D2D1_GRADIENT_STOP {
            position: 0.45,
            color: color_f(rgb, 0.38),
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: color_f(rgb, 0.0),
        },
    ];
    // SAFETY: stops outlive the collection, and the brush is used before it drops.
    let collection = unsafe {
        target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
    };
    let Ok(collection) = collection else {
        return;
    };
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        startPoint: D2D_POINT_2F { x: 0.0, y },
        endPoint: D2D_POINT_2F {
            x: 0.0,
            y: y + length,
        },
    };
    // SAFETY: collection belongs to this target. None skips the optional brush transform.
    let brush = unsafe { target.CreateLinearGradientBrush(&props, None, &collection) };
    let Ok(brush) = brush else {
        return;
    };
    let area = D2D_RECT_F {
        left: 0.0,
        top: y,
        right: width,
        bottom: y + length,
    };
    // SAFETY: brush is a brush on this target, and the rect is finite.
    unsafe { target.FillRectangle(&area, &brush) };
    if let Some(start) = stamp {
        SHADOW_NS.with(|slot| meter_add(slot, start));
    }
}

/// Soft card shadow: a few offset rounded rects, cooler in light mode.
pub fn shadow(target: &ID2D1HwndRenderTarget, rect: Rect, radius: f32, palette: &Palette) {
    // Spread a little and sit just below the card. A same-size rect shifted
    // down reads as a second edge, and shows through a translucent fill.
    let layers = [(8.0, 5.0, 0.045), (3.0, 2.0, 0.06), (0.0, 1.0, 0.05)];
    for (spread, dy, alpha) in layers {
        fill(
            target,
            Rect::new(
                rect.x - spread * 0.45,
                rect.y + dy,
                rect.w + spread * 0.9,
                rect.h,
            ),
            radius + spread * 0.2,
            palette.shadow,
            alpha,
        );
    }
}

/// Focus ring contracts from 6px out to 2.5px while fading in. Same curve as the studio edits.
pub fn focus_ring(
    target: &ID2D1HwndRenderTarget,
    rect: Rect,
    radius: f32,
    color: [u8; 3],
    gain: f32,
) {
    if gain <= 0.01 {
        return;
    }
    let off = 6.0 + (2.5 - 6.0) * gain;
    stroke(
        target,
        Rect::new(
            rect.x - off,
            rect.y - off,
            rect.w + off * 2.0,
            rect.h + off * 2.0,
        ),
        radius + off,
        color,
        gain,
        1.5,
    );
}

/// Drawing cursor for one glyph: the box centre, the scale factor derived from
/// the box size, and the two colours (ink for the mark, hole for the cut-outs).
struct Marks {
    cx: f32,
    cy: f32,
    top: f32,
    scale: f32,
    ink: [u8; 3],
    hole: [u8; 3],
}

impl Marks {
    fn fill(&self, target: &ID2D1HwndRenderTarget, rect: Rect, radius: f32, color: [u8; 3]) {
        fill(target, rect, radius, color, 1.0);
    }

    /// Rect expressed in glyph units relative to the box centre.
    fn at(&self, dx: f32, dy: f32, w: f32, h: f32) -> Rect {
        Rect::new(
            self.cx + dx * self.scale,
            self.top + dy * self.scale,
            w * self.scale,
            h * self.scale,
        )
    }

    fn line(&self, target: &ID2D1HwndRenderTarget, from: (f32, f32), to: (f32, f32), width: f32) {
        line(
            target,
            from.0,
            from.1,
            to.0,
            to.1,
            self.ink,
            1.0,
            width * self.scale,
        );
    }
}

/// Device and toolbar marks. Geometry follows the studio paint_mark, scaled to the box.
pub fn glyph(target: &ID2D1HwndRenderTarget, kind: Glyph, rect: Rect, ink: [u8; 3], hole: [u8; 3]) {
    let (cx, cy) = rect.center();
    let scale = (rect.w.min(rect.h) / 24.0).clamp(0.6, 2.4);
    let marks = Marks {
        cx,
        cy,
        top: cy - 10.0 * scale,
        scale,
        ink,
        hole,
    };
    match kind {
        Glyph::Mouse => mouse(target, &marks),
        Glyph::Headphone => headphone(target, &marks),
        Glyph::Keyboard => keyboard(target, &marks),
        Glyph::Gamepad => gamepad(target, &marks),
        Glyph::Custom => custom(target, &marks),
        Glyph::Add => add(target, &marks),
        Glyph::Refresh => refresh(target, &marks),
        Glyph::Close => close(target, &marks),
        Glyph::Gear => gear(target, &marks),
        Glyph::More => more(target, &marks),
    }
}

fn mouse(target: &ID2D1HwndRenderTarget, marks: &Marks) {
    marks.fill(
        target,
        marks.at(-6.0, 0.0, 12.0, 18.0),
        6.0 * marks.scale,
        marks.ink,
    );
    marks.fill(
        target,
        marks.at(-1.0, 3.0, 2.0, 5.0),
        marks.scale,
        marks.hole,
    );
}

fn headphone(target: &ID2D1HwndRenderTarget, marks: &Marks) {
    marks.fill(
        target,
        marks.at(-9.0, 1.0, 18.0, 5.0),
        2.5 * marks.scale,
        marks.ink,
    );
    marks.fill(
        target,
        marks.at(-10.0, 4.0, 4.0, 9.0),
        2.0 * marks.scale,
        marks.ink,
    );
    marks.fill(
        target,
        marks.at(6.0, 4.0, 4.0, 9.0),
        2.0 * marks.scale,
        marks.ink,
    );
}

fn keyboard(target: &ID2D1HwndRenderTarget, marks: &Marks) {
    marks.fill(
        target,
        marks.at(-11.0, 6.0, 22.0, 10.0),
        2.0 * marks.scale,
        marks.ink,
    );
    for offset in [-8.0_f32, -2.0, 4.0] {
        marks.fill(
            target,
            marks.at(offset, 8.0, 4.0, 3.0),
            marks.scale,
            marks.hole,
        );
    }
}

fn gamepad(target: &ID2D1HwndRenderTarget, marks: &Marks) {
    marks.fill(
        target,
        marks.at(-8.0, 2.0, 16.0, 16.0),
        8.0 * marks.scale,
        marks.ink,
    );
    marks.fill(
        target,
        marks.at(-3.0, 7.0, 6.0, 6.0),
        3.0 * marks.scale,
        marks.hole,
    );
}

fn custom(target: &ID2D1HwndRenderTarget, marks: &Marks) {
    marks.fill(
        target,
        marks.at(-2.0, 0.0, 4.0, 18.0),
        marks.scale,
        marks.ink,
    );
    marks.fill(
        target,
        marks.at(-8.0, 7.0, 16.0, 4.0),
        marks.scale,
        marks.ink,
    );
    marks.fill(
        target,
        marks.at(-1.0, 7.0, 2.0, 4.0),
        0.5 * marks.scale,
        marks.hole,
    );
}

fn add(target: &ID2D1HwndRenderTarget, marks: &Marks) {
    marks.fill(
        target,
        Rect::new(
            marks.cx - 7.0 * marks.scale,
            marks.cy - 1.4 * marks.scale,
            14.0 * marks.scale,
            2.8 * marks.scale,
        ),
        1.2 * marks.scale,
        marks.ink,
    );
    marks.fill(
        target,
        Rect::new(
            marks.cx - 1.4 * marks.scale,
            marks.cy - 7.0 * marks.scale,
            2.8 * marks.scale,
            14.0 * marks.scale,
        ),
        1.2 * marks.scale,
        marks.ink,
    );
}

fn refresh(target: &ID2D1HwndRenderTarget, marks: &Marks) {
    let (cx, cy, scale) = (marks.cx, marks.cy, marks.scale);
    let radius = 6.4 * scale;
    let stroke = 1.75;
    let end = -0.55_f32;
    let start = end - 4.7_f32;
    let steps = 22;
    let mut previous = None;
    for index in 0..=steps {
        let angle = start + (end - start) * (index as f32 / steps as f32);
        let point = (cx + radius * angle.cos(), cy + radius * angle.sin());
        if let Some(previous) = previous {
            marks.line(target, previous, point, stroke);
        }
        previous = Some(point);
    }
    let tip = (cx + radius * end.cos(), cy + radius * end.sin());
    let tangent = (-end.sin(), end.cos());
    let normal = (-tangent.1, tangent.0);
    let head = 4.4 * scale;
    let wing = 2.6 * scale;
    for side in [1.0_f32, -1.0] {
        marks.line(
            target,
            tip,
            (
                tip.0 - tangent.0 * head + normal.0 * wing * side,
                tip.1 - tangent.1 * head + normal.1 * wing * side,
            ),
            stroke,
        );
    }
}

fn close(target: &ID2D1HwndRenderTarget, marks: &Marks) {
    let arm = 6.0 * marks.scale;
    let (cx, cy) = (marks.cx, marks.cy);
    marks.line(target, (cx - arm, cy - arm), (cx + arm, cy + arm), 2.0);
    marks.line(target, (cx + arm, cy - arm), (cx - arm, cy + arm), 2.0);
}

fn gear(target: &ID2D1HwndRenderTarget, marks: &Marks) {
    marks.fill(
        target,
        Rect::new(
            marks.cx - 8.0 * marks.scale,
            marks.cy - 8.0 * marks.scale,
            16.0 * marks.scale,
            16.0 * marks.scale,
        ),
        8.0 * marks.scale,
        marks.ink,
    );
    marks.fill(
        target,
        Rect::new(
            marks.cx - 3.0 * marks.scale,
            marks.cy - 3.0 * marks.scale,
            6.0 * marks.scale,
            6.0 * marks.scale,
        ),
        3.0 * marks.scale,
        marks.hole,
    );
}

fn more(target: &ID2D1HwndRenderTarget, marks: &Marks) {
    for offset in [-6.0_f32, 0.0, 6.0] {
        ellipse(
            target,
            marks.cx + offset * marks.scale,
            marks.cy,
            1.6 * marks.scale,
            1.6 * marks.scale,
            marks.ink,
            1.0,
        );
    }
}
pub fn control_radius() -> f32 {
    CONTROL_RADIUS
}

pub fn card_radius() -> f32 {
    CARD_RADIUS
}

#[cfg(test)]
mod tests {
    use super::{evict_before_insert, fnv1a, IMAGE_CACHE, LAYOUT_CACHE};

    #[test]
    fn eviction_only_kicks_in_at_the_cap() {
        // Under the cap nothing is dropped, so a static page keeps its layouts.
        assert_eq!(evict_before_insert(0, LAYOUT_CACHE), 0);
        assert_eq!(evict_before_insert(LAYOUT_CACHE - 1, LAYOUT_CACHE), 0);
        // At the cap the oldest half goes, not the whole table.
        assert_eq!(
            evict_before_insert(LAYOUT_CACHE, LAYOUT_CACHE),
            LAYOUT_CACHE / 2
        );
        assert_eq!(
            evict_before_insert(IMAGE_CACHE, IMAGE_CACHE),
            IMAGE_CACHE / 2
        );
        // A tiny cap still evicts one entry instead of looping forever.
        assert_eq!(evict_before_insert(1, 1), 1);
    }

    #[test]
    fn fnv1a_matches_the_reference_vector() {
        // Known FNV-1a 64 results; a change here invalidates both caches, so it
        // must be a deliberate edit rather than an accident.
        assert_eq!(fnv1a(b"", 0), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a", 0), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a(b"foobar", 0), 0x8594_4171_f739_67e8);
        // The seed is XORed into the start state, so a different seed changes
        // the hash but keeps the same avalanche behaviour.
        assert_ne!(fnv1a(b"a", 1), fnv1a(b"a", 2));
        assert_ne!(fnv1a(b"abc", 1), fnv1a(b"abd", 1));
    }
}
