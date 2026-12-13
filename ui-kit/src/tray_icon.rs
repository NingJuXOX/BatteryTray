//! Device silhouettes from the shared glyph raster.
//!
//! glyph::glyph_alpha is the same coverage drawing the notification icon uses.
//! The alpha mask is cached; only the tint is uploaded again when the theme colour moves.

use crate::geom::Rect;
use crate::interact::Glyph;
use std::cell::RefCell;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1HwndRenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

struct TrayMask {
    kind: &'static str,
    px: u32,
    alpha: Vec<u8>,
}

struct TrayBitmap {
    kind: &'static str,
    px: u32,
    color: [u8; 3],
    bitmap: ID2D1Bitmap,
}

thread_local! {
    static MASKS: RefCell<Vec<TrayMask>> = const { RefCell::new(Vec::new()) };
    static BITMAPS: RefCell<Vec<TrayBitmap>> = const { RefCell::new(Vec::new()) };
    static PIXELS: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

pub fn drop_bitmaps() {
    BITMAPS.with(|slot| slot.borrow_mut().clear());
}

fn kind_name(kind: Glyph) -> Option<&'static str> {
    match kind {
        Glyph::Mouse => Some("mouse"),
        Glyph::Keyboard => Some("keyboard"),
        Glyph::Headphone => Some("headphone"),
        Glyph::Gamepad => Some("gamepad"),
        Glyph::Custom => Some("device"),
        _ => None,
    }
}

fn mask(kind: &'static str, px: u32) -> Vec<u8> {
    MASKS.with(|slot| {
        let mut masks = slot.borrow_mut();
        if let Some(found) = masks.iter().find(|item| item.kind == kind && item.px == px) {
            return found.alpha.clone();
        }
        let alpha = crate::glyph::glyph_alpha(kind, px);
        masks.push(TrayMask {
            kind,
            px,
            alpha: alpha.clone(),
        });
        alpha
    })
}

fn tint(alpha: &[u8], ink: [u8; 3], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(alpha.len() * 4);
    for &coverage in alpha {
        let weight = u32::from(coverage);
        out.push(((u32::from(ink[2]) * weight) / 255) as u8);
        out.push(((u32::from(ink[1]) * weight) / 255) as u8);
        out.push(((u32::from(ink[0]) * weight) / 255) as u8);
        out.push(coverage);
    }
}

fn rect_f(rect: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.x,
        top: rect.y,
        right: rect.right(),
        bottom: rect.bottom(),
    }
}

/// Draws one tray silhouette. Returns false for toolbar marks, or when the
/// bitmap could not be created, so the caller can fall back.
pub fn draw(
    target: &ID2D1HwndRenderTarget,
    kind: Glyph,
    rect: Rect,
    ink: [u8; 3],
    opacity: f32,
) -> bool {
    let Some(kind) = kind_name(kind) else {
        return false;
    };
    if rect.w < 8.0 || rect.h < 8.0 || opacity <= 0.01 {
        return true;
    }
    let mut dpi_x = 0.0;
    let mut dpi_y = 0.0;
    // SAFETY: both pointers are locals and outlive the call.
    unsafe { target.GetDpi(&mut dpi_x, &mut dpi_y) };
    let dpi = if dpi_x >= 48.0 { dpi_x } else { 96.0 };
    let _unused_dpi = dpi_y;
    let side = rect.w.min(rect.h);
    let px = ((side * dpi / 96.0).round() as u32).clamp(16, 256);
    let alpha = mask(kind, px);
    if alpha.len() != (px as usize) * (px as usize) {
        return false;
    }
    let ready = PIXELS.with(|slot| {
        let mut pixels = slot.borrow_mut();
        tint(&alpha, ink, &mut pixels);
        BITMAPS.with(|bitmaps| upload(target, bitmaps, kind, px, ink, dpi, &pixels))
    });
    if !ready {
        return false;
    }
    let dip = px as f32 * 96.0 / dpi;
    let dest = rect_f(Rect::new(
        rect.x + (rect.w - dip) * 0.5,
        rect.y + (rect.h - dip) * 0.5,
        dip,
        dip,
    ));
    BITMAPS.with(|slot| {
        let bitmaps = slot.borrow();
        let Some(found) = bitmaps
            .iter()
            .find(|item| item.kind == kind && item.px == px)
        else {
            return false;
        };
        // SAFETY: the bitmap was created on this render target.
        // This overload reports nothing; a stale bitmap is dropped with the target.
        unsafe {
            target.DrawBitmap(
                &found.bitmap,
                Some(&dest),
                opacity,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        true
    })
}

fn upload(
    target: &ID2D1HwndRenderTarget,
    bitmaps: &RefCell<Vec<TrayBitmap>>,
    kind: &'static str,
    px: u32,
    ink: [u8; 3],
    dpi: f32,
    pixels: &[u8],
) -> bool {
    let mut bitmaps = bitmaps.borrow_mut();
    if let Some(found) = bitmaps
        .iter_mut()
        .find(|item| item.kind == kind && item.px == px)
    {
        if found.color == ink {
            return true;
        }
        // SAFETY: pixels match the bitmap width, height and 4-byte pitch.
        let copied = unsafe {
            found
                .bitmap
                .CopyFromMemory(None, pixels.as_ptr().cast(), px * 4)
        };
        if copied.is_err() {
            return false;
        }
        found.color = ink;
        return true;
    }
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: windows::Win32::Graphics::Direct2D::Common::D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: dpi,
        dpiY: dpi,
    };
    let size = D2D_SIZE_U {
        width: px,
        height: px,
    };
    // SAFETY: pixels outlive the call. Pitch is four bytes per pixel.
    let created =
        unsafe { target.CreateBitmap(size, Some(pixels.as_ptr().cast()), px * 4, &props) };
    let Ok(bitmap) = created else {
        return false;
    };
    bitmaps.push(TrayBitmap {
        kind,
        px,
        color: ink,
        bitmap,
    });
    true
}

#[cfg(test)]
mod tests {
    #[test]
    fn tray_mouse_is_not_the_keyboard() {
        let mouse = crate::glyph::glyph_alpha("mouse", 32);
        let keyboard = crate::glyph::glyph_alpha("keyboard", 32);
        assert_ne!(mouse, keyboard);
        assert!(mouse.iter().any(|pixel| *pixel > 0));
    }
}
