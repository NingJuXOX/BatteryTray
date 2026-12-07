//! Direct2D painter for the compact panel only.
//!
//! The tray and the other windows stay on the GDI theme. This painter owns the
//! Direct2D factory and the window render target; dropping it releases both.

use super::theme::{
    BUTTON_DISABLED_BG, BUTTON_TEXT, CARD_SURFACE, CHECK_BOX_BG, GHOST_BG, MUTED, PRIMARY_BG, TEXT,
    WINDOW_BG,
};
use crate::icon::{custom_glyph_rgba, device_glyph_rgba};
use std::collections::HashMap;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

/// A rectangle in logical pixels, the same space `place!` uses.
#[derive(Clone, Copy)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// One device card for a single frame.
pub struct CardScene {
    pub name: String,
    pub percent: String,
    pub status: String,
    pub color: [u8; 3],
    pub kind: String,
    pub custom: String,
    pub rect: Rect,
}

/// Everything the panel draws besides the minutes field, which stays a real
/// edit control so the caret does not have to be reinvented.
/// Which drawn control the pointer is over. The minutes field is a real
/// edit control, so it is not included.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hover {
    None,
    Add,
    Refresh,
    About,
    Switch,
    Card(usize),
}

pub struct Scene<'a> {
    pub appear: f32,
    /// Toolbar fade, 0 to 1. It finishes before the card float.
    pub fade: f32,
    /// Card scale, 0 to 1 over 0.4 seconds.
    pub scale: f32,
    pub switch: f32,
    pub hover: Hover,
    pub refresh_enabled: bool,
    pub status: &'a str,
    pub status_rect: Rect,
    pub toolbar: Toolbar,
    pub cards: &'a [CardScene],
    /// 0 on the device page, 1 on about or the wizard. Drives the crossfade.
    pub page: f32,
    /// When set, only the background is painted so hosted controls can show.
    pub cover: bool,
    /// About text. Empty means the card grid.
    pub about: &'a str,
}

/// Toolbar hit targets. Drawing and clicks share this so they cannot drift.
#[derive(Clone, Copy)]
pub struct Toolbar {
    pub add: Rect,
    pub refresh: Rect,
    pub about: Rect,
    pub switch: Rect,
    pub label: Rect,
    pub field: Rect,
    pub unit: Rect,
    pub alert_label: Rect,
    pub alert_field: Rect,
    pub alert_unit: Rect,
}

/// Smoothstep so the open motion eases instead of moving at a constant speed.
fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Each card waits a little, then rises across the rest of the one-second float.
fn card_progress(global: f32, index: usize) -> f32 {
    let start = (index as f32).min(5.0) * 0.04;
    let span = (1.0 - start).max(0.01);
    ease((global - start) / span)
}

/// Scales later drawing about a point. The caller must [`reset_transform`].
fn scale_about(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, scale: f32) {
    let matrix = Matrix3x2 {
        M11: scale,
        M12: 0.0,
        M21: 0.0,
        M22: scale,
        M31: cx - scale * cx,
        M32: cy - scale * cy,
    };
    // SAFETY: the matrix outlives the call. The next card resets it.
    unsafe { target.SetTransform(&matrix) };
}

fn reset_transform(target: &ID2D1HwndRenderTarget) {
    let matrix = Matrix3x2 {
        M11: 1.0,
        M12: 0.0,
        M21: 0.0,
        M22: 1.0,
        M31: 0.0,
        M32: 0.0,
    };
    // SAFETY: identity matrix outlives the call.
    unsafe { target.SetTransform(&matrix) };
}

/// Moves `current` toward `target` by one `duration_ms` slice of `dt_ms`.
pub fn approach(current: f32, target: f32, dt_ms: f32, duration_ms: f32) -> f32 {
    if duration_ms <= 0.0 || (current - target).abs() < 0.001 {
        return target;
    }
    let step = dt_ms / duration_ms;
    if current < target {
        (current + step).min(target)
    } else {
        (current - step).max(target)
    }
}

pub struct PanelPainter {
    factory: ID2D1Factory,
    // Kept so the text formats stay valid for the painter's lifetime.
    _write: IDWriteFactory,
    target: Option<ID2D1HwndRenderTarget>,
    button: IDWriteTextFormat,
    name: IDWriteTextFormat,
    column: IDWriteTextFormat,
    small: IDWriteTextFormat,
    glyphs: HashMap<String, ID2D1Bitmap>,
}

impl PanelPainter {
    /// Creates the factories. The window target is created on the first paint,
    /// once the window has a real client size.
    pub fn open() -> crate::error::Result<Self> {
        // SAFETY: no options pointer; the returned factories are reference-counted.
        let factory: ID2D1Factory = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|error| crate::error::BatteryTrayError::Gui(error.to_string()))?
        };
        // SAFETY: no options pointer; the factory is reference-counted.
        let write: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|error| crate::error::BatteryTrayError::Gui(error.to_string()))?
        };
        let button = text_format(&write, 14.0, false, true)?;
        let name = text_format(&write, 14.0, false, false)?;
        let column = text_format(&write, 16.0, true, true)?;
        let small = text_format(&write, 11.0, false, true)?;
        Ok(Self {
            factory,
            _write: write,
            target: None,
            button,
            name,
            column,
            small,
            glyphs: HashMap::new(),
        })
    }

    /// Paints one frame. `dpi` is the scale `place!` uses, times 96.
    pub fn paint(
        &mut self,
        hwnd: windows::Win32::Foundation::HWND,
        dpi: f32,
        scene: &Scene<'_>,
    ) -> crate::error::Result<()> {
        self.ensure_target(hwnd, dpi)?;
        let Some(target) = self.target.clone() else {
            return Ok(());
        };
        // SAFETY: the target was created for this HWND and is still alive.
        unsafe { target.BeginDraw() };
        let drawn = self.draw(&target, dpi, scene);
        // SAFETY: ends the draw started above on this same target.
        let finished = unsafe { target.EndDraw(None, None) };
        if finished.is_err() {
            // The device was lost or the window was resized out from under us.
            // The next paint creates a new target. Bitmaps belong to the old one.
            self.target = None;
            self.glyphs.clear();
        }
        drawn
    }

    fn ensure_target(
        &mut self,
        hwnd: windows::Win32::Foundation::HWND,
        dpi: f32,
    ) -> crate::error::Result<()> {
        let physical = client_size(hwnd);
        if let Some(target) = self.target.clone() {
            // SAFETY: reads the target's pixel size; the pointer is a local.
            let current = unsafe { target.GetPixelSize() };
            if current.width == physical.width && current.height == physical.height {
                return Ok(());
            }
            // SAFETY: physical is the current client size of this target's window.
            if unsafe { target.Resize(&physical) }.is_ok() {
                // SAFETY: dpi matches the scale used by place!.
                unsafe { target.SetDpi(dpi, dpi) };
                return Ok(());
            }
            self.target = None;
            self.glyphs.clear();
        }
        let render = D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: windows::Win32::Graphics::Direct2D::Common::D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: dpi,
            dpiY: dpi,
            ..Default::default()
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: physical,
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        // SAFETY: hwnd is the panel window; both property structs outlive the call.
        let target = unsafe {
            self.factory
                .CreateHwndRenderTarget(&render, &hwnd_props)
                .map_err(|error| crate::error::BatteryTrayError::Gui(error.to_string()))?
        };
        // SAFETY: grayscale avoids ClearType fringes on the dark background.
        unsafe { target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
        self.target = Some(target);
        Ok(())
    }

    fn draw(
        &mut self,
        target: &ID2D1HwndRenderTarget,
        dpi: f32,
        scene: &Scene<'_>,
    ) -> crate::error::Result<()> {
        let appear = scene.appear.clamp(0.0, 1.0);
        let fade = ease(scene.fade.clamp(0.0, 1.0));
        clear(target, WINDOW_BG, 1.0);
        let page_fade = ease(scene.page.clamp(0.0, 1.0));
        if scene.cover {
            // A partial clear composites over whatever GDI just erased, which
            // is white. The cover has to be the window colour at full opacity.
            clear(target, WINDOW_BG, 1.0);
            return Ok(());
        }
        if !scene.about.is_empty() {
            let page = Rect {
                x: 48.0,
                y: 72.0,
                w: 520.0,
                h: 180.0,
            };
            let slide = page.y + (1.0 - page_fade) * 18.0;
            let page = Rect { y: slide, ..page };
            fill_round(target, page, 16.0, CARD_SURFACE, page_fade.max(0.2));
            draw_text(
                target,
                &self.button,
                "电量托盘",
                Rect {
                    x: page.x + 28.0,
                    y: page.y + 24.0,
                    w: page.w - 56.0,
                    h: 36.0,
                },
                TEXT,
                1.0,
            );
            draw_text(
                target,
                &self.name,
                scene.about,
                Rect {
                    x: page.x + 28.0,
                    y: page.y + 68.0,
                    w: page.w - 56.0,
                    h: 90.0,
                },
                MUTED,
                1.0,
            );
            return Ok(());
        }
        let bar = fade;
        let hot = scene.hover;
        fill_round(
            target,
            scene.toolbar.add,
            12.0,
            lift(PRIMARY_BG, hot == Hover::Add),
            bar,
        );
        draw_text(
            target,
            &self.button,
            "新增",
            scene.toolbar.add,
            BUTTON_TEXT,
            bar,
        );
        let refresh_bg = if scene.refresh_enabled {
            GHOST_BG
        } else {
            BUTTON_DISABLED_BG
        };
        fill_round(
            target,
            scene.toolbar.refresh,
            12.0,
            lift(refresh_bg, hot == Hover::Refresh && scene.refresh_enabled),
            bar,
        );
        draw_text(
            target,
            &self.button,
            "刷新",
            scene.toolbar.refresh,
            BUTTON_TEXT,
            bar,
        );
        fill_round(
            target,
            scene.toolbar.about,
            12.0,
            lift(GHOST_BG, hot == Hover::About),
            bar,
        );
        draw_text(
            target,
            &self.button,
            "关于",
            scene.toolbar.about,
            BUTTON_TEXT,
            bar,
        );
        draw_text(target, &self.name, "间隔", scene.toolbar.label, TEXT, bar);
        draw_text(target, &self.name, "分钟", scene.toolbar.unit, TEXT, bar);
        if scene.toolbar.alert_label.w > 0.0 {
            draw_text(
                target,
                &self.name,
                "提醒",
                scene.toolbar.alert_label,
                TEXT,
                bar,
            );
            draw_text(target, &self.name, "%", scene.toolbar.alert_unit, TEXT, bar);
        }
        draw_switch(
            target,
            &self.name,
            scene.toolbar.switch,
            scene.switch,
            bar,
            hot == Hover::Switch,
        );
        if !scene.status.is_empty() {
            draw_text(
                target,
                &self.small,
                scene.status,
                scene.status_rect,
                MUTED,
                bar,
            );
        }

        for (index, card) in scene.cards.iter().enumerate() {
            let local = card_progress(appear, index);
            let mut rect = card.rect;
            rect.y += (1.0 - local) * 36.0;
            let grown = 0.86 + 0.14 * ease(scene.scale);
            scale_about(target, rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, grown);
            fill_round(
                target,
                rect,
                12.0,
                lift(CARD_SURFACE, hot == Hover::Card(index)),
                fade,
            );
            let gutter = 48.0;
            let middle = Rect {
                x: rect.x + gutter,
                y: rect.y + 16.0,
                w: (rect.w - gutter * 2.0).max(48.0),
                h: rect.h - 32.0,
            };
            let glyph = self.draw_glyph(target, dpi, card, middle, fade);
            if glyph.is_err() {
                reset_transform(target);
                return glyph;
            }
            draw_vertical(
                target,
                &self.column,
                &card.name,
                Rect {
                    x: rect.x + 6.0,
                    y: rect.y + 12.0,
                    w: 36.0,
                    h: rect.h - 24.0,
                },
                TEXT,
                fade,
            );
            if !card.status.is_empty() {
                draw_text(
                    target,
                    &self.small,
                    &card.status,
                    Rect {
                        x: middle.x,
                        y: middle.y + middle.h - 16.0,
                        w: middle.w,
                        h: 16.0,
                    },
                    MUTED,
                    fade,
                );
            }
            draw_vertical(
                target,
                &self.column,
                &card.percent,
                Rect {
                    x: rect.x + rect.w - 42.0,
                    y: rect.y + 12.0,
                    w: 36.0,
                    h: rect.h - 24.0,
                },
                card.color,
                fade,
            );
            reset_transform(target);
        }
        Ok(())
    }

    fn draw_glyph(
        &mut self,
        target: &ID2D1HwndRenderTarget,
        dpi: f32,
        card: &CardScene,
        rect: Rect,
        appear: f32,
    ) -> crate::error::Result<()> {
        let size = rect.w.min(rect.h).clamp(72.0, 160.0) as u32;
        let key = format!("{}|{}|{size}", card.kind, card.custom);
        if !self.glyphs.contains_key(&key) {
            let image = if card.custom.is_empty() {
                device_glyph_rgba(&card.kind, size, TEXT)
            } else {
                match custom_glyph_rgba(Path::new(&card.custom), size) {
                    Ok(image) => image,
                    Err(_) => device_glyph_rgba("device", size, TEXT),
                }
            };
            let bitmap = rgba_bitmap(target, &image, dpi)?;
            self.glyphs.insert(key.clone(), bitmap);
        }
        let Some(bitmap) = self.glyphs.get(&key) else {
            return Ok(());
        };
        let side = size as f32;
        let dest = rect_f(Rect {
            x: rect.x + (rect.w - side) * 0.5,
            y: rect.y + (rect.h - side) * 0.5,
            w: side,
            h: side,
        });
        // SAFETY: the bitmap was created on this render target.
        unsafe {
            target.DrawBitmap(
                bitmap,
                Some(&dest),
                appear,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        Ok(())
    }
}

fn draw_vertical(
    target: &ID2D1HwndRenderTarget,
    format: &IDWriteTextFormat,
    text: &str,
    column: Rect,
    color: [u8; 3],
    alpha: f32,
) {
    let chars: Vec<char> = text.chars().filter(|item| !item.is_whitespace()).collect();
    if chars.is_empty() {
        return;
    }
    let slot = (column.h / chars.len() as f32).clamp(18.0, 28.0);
    let shown = ((column.h / slot).floor() as usize).max(1).min(chars.len());
    let used = slot * shown as f32;
    let mut y = column.y + (column.h - used).max(0.0) * 0.5;
    for ch in chars.into_iter().take(shown) {
        draw_text(
            target,
            format,
            &ch.to_string(),
            Rect {
                x: column.x,
                y,
                w: column.w,
                h: slot,
            },
            color,
            alpha,
        );
        y += slot;
    }
}

fn text_format(
    write: &IDWriteFactory,
    size: f32,
    bold: bool,
    center: bool,
) -> crate::error::Result<IDWriteTextFormat> {
    let family = wide("Microsoft YaHei UI");
    let locale = wide("zh-cn");
    let weight = if bold {
        DWRITE_FONT_WEIGHT_BOLD
    } else {
        DWRITE_FONT_WEIGHT_NORMAL
    };
    // SAFETY: both strings are null-terminated and outlive the call.
    let format = unsafe {
        write
            .CreateTextFormat(
                PCWSTR(family.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                PCWSTR(locale.as_ptr()),
            )
            .map_err(|error| crate::error::BatteryTrayError::Gui(error.to_string()))?
    };
    let align = if center {
        DWRITE_TEXT_ALIGNMENT_CENTER
    } else {
        DWRITE_TEXT_ALIGNMENT_LEADING
    };
    // SAFETY: the format was just created and is not shared yet.
    unsafe {
        if format.SetTextAlignment(align).is_err() {
            return Err(crate::error::BatteryTrayError::Gui(
                "无法设置文字对齐".to_owned(),
            ));
        }
        if format
            .SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)
            .is_err()
        {
            return Err(crate::error::BatteryTrayError::Gui(
                "无法设置段落对齐".to_owned(),
            ));
        }
    }
    Ok(format)
}

fn lift(rgb: [u8; 3], hot: bool) -> [u8; 3] {
    if !hot {
        return rgb;
    }
    rgb.map(|channel| channel.saturating_add(24))
}

fn draw_switch(
    target: &ID2D1HwndRenderTarget,
    format: &IDWriteTextFormat,
    slot: Rect,
    shown: f32,
    alpha: f32,
    hot: bool,
) {
    draw_text(
        target,
        format,
        "开机自启",
        Rect {
            x: slot.x,
            y: slot.y,
            w: slot.w - 36.0,
            h: slot.h,
        },
        TEXT,
        alpha,
    );
    let track = Rect {
        x: slot.x + slot.w - 32.0,
        y: slot.y + (slot.h - 16.0) / 2.0,
        w: 28.0,
        h: 16.0,
    };
    let on = shown.clamp(0.0, 1.0);
    let track_color = lift(mix(CHECK_BOX_BG, PRIMARY_BG, on), hot);
    fill_round(target, track, 8.0, track_color, alpha);
    let knob = D2D1_ELLIPSE {
        point: D2D_POINT_2F {
            x: track.x + 8.0 + on * 12.0,
            y: track.y + 8.0,
        },
        radiusX: 6.0,
        radiusY: 6.0,
    };
    fill_ellipse(target, &knob, [255, 255, 255], alpha);
}

fn clear(target: &ID2D1HwndRenderTarget, rgb: [u8; 3], alpha: f32) {
    let color = color_f(rgb, alpha);
    // SAFETY: Clear only writes the render target's back buffer.
    unsafe { target.Clear(Some(&color)) };
}

fn fill_round(target: &ID2D1HwndRenderTarget, rect: Rect, radius: f32, rgb: [u8; 3], alpha: f32) {
    let rounded = D2D1_ROUNDED_RECT {
        rect: rect_f(rect),
        radiusX: radius,
        radiusY: radius,
    };
    let Ok(brush) = brush(target, rgb, alpha) else {
        return;
    };
    // SAFETY: brush and rect belong to this target and outlive the call.
    unsafe { target.FillRoundedRectangle(&rounded, &brush) };
}

fn fill_ellipse(target: &ID2D1HwndRenderTarget, ellipse: &D2D1_ELLIPSE, rgb: [u8; 3], alpha: f32) {
    let Ok(brush) = brush(target, rgb, alpha) else {
        return;
    };
    // SAFETY: brush and ellipse belong to this target and outlive the call.
    unsafe { target.FillEllipse(ellipse, &brush) };
}

fn draw_text(
    target: &ID2D1HwndRenderTarget,
    format: &IDWriteTextFormat,
    text: &str,
    rect: Rect,
    rgb: [u8; 3],
    alpha: f32,
) {
    if text.is_empty() || alpha <= 0.0 {
        return;
    }
    let Ok(brush) = brush(target, rgb, alpha) else {
        return;
    };
    let chars = text.encode_utf16().collect::<Vec<_>>();
    let layout = rect_f(rect);
    // SAFETY: chars and layout outlive the call; the brush belongs to this target.
    unsafe {
        target.DrawText(
            &chars,
            format,
            &layout,
            &brush,
            windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn brush(
    target: &ID2D1HwndRenderTarget,
    rgb: [u8; 3],
    alpha: f32,
) -> windows::core::Result<ID2D1SolidColorBrush> {
    let color = color_f(rgb, alpha);
    // SAFETY: color is a local and outlives the call.
    unsafe { target.CreateSolidColorBrush(&color, None) }
}

fn rgba_bitmap(
    target: &ID2D1HwndRenderTarget,
    image: &image::RgbaImage,
    dpi: f32,
) -> crate::error::Result<ID2D1Bitmap> {
    let width = image.width();
    let height = image.height();
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for pixel in image.pixels() {
        let alpha = u32::from(pixel[3]);
        pixels.push(((u32::from(pixel[2]) * alpha) / 255) as u8);
        pixels.push(((u32::from(pixel[1]) * alpha) / 255) as u8);
        pixels.push(((u32::from(pixel[0]) * alpha) / 255) as u8);
        pixels.push(pixel[3]);
    }
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: windows::Win32::Graphics::Direct2D::Common::D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: dpi,
        dpiY: dpi,
    };
    let size = D2D_SIZE_U { width, height };
    // SAFETY: pixels outlives the call; pitch is four bytes per pixel.
    unsafe {
        target
            .CreateBitmap(size, Some(pixels.as_ptr().cast()), width * 4, &props)
            .map_err(|error| crate::error::BatteryTrayError::Gui(error.to_string()))
    }
}

fn client_size(hwnd: windows::Win32::Foundation::HWND) -> D2D_SIZE_U {
    let mut rect = windows::Win32::Foundation::RECT::default();
    // SAFETY: rect is a local; a failed call leaves it zero and the next paint retries.
    unsafe {
        if windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect).is_err() {
            return D2D_SIZE_U {
                width: 1,
                height: 1,
            };
        }
    }
    D2D_SIZE_U {
        width: rect.right.saturating_sub(rect.left).max(1) as u32,
        height: rect.bottom.saturating_sub(rect.top).max(1) as u32,
    }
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
        a: alpha.clamp(0.0, 1.0),
    }
}

fn mix(from: [u8; 3], to: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let blend = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    [
        blend(from[0], to[0]),
        blend(from[1], to[1]),
        blend(from[2], to[2]),
    ]
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::approach;

    #[test]
    fn approach_reaches_the_target_without_passing_it() {
        let halfway = approach(0.0, 1.0, 60.0, 120.0);
        assert!((halfway - 0.5).abs() < 0.001, "{halfway}");
        assert_eq!(approach(0.9, 1.0, 60.0, 120.0), 1.0);
        assert_eq!(approach(1.0, 0.0, 120.0, 120.0), 0.0);
    }
}
