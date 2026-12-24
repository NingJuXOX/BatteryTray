//! Appearance cache (`ui-cache.json`), theme/color helpers, DWM caption
//! painting, and custom device icon rendering bridge.

use super::{devices, Shell, CH_LIGHT, THEME_ID};
use crate::icon::TrayStyle;
use ningora::anim::TrackId;
use ningora::geom::Rect;
use ningora::interact::Glyph;
use ningora::paint;
use ningora::theme::{ThemeMode, ACCENTS};
use ningora::widgets::{self, GaugeStyle};
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};

pub(super) fn draw_art(paint: &mut widgets::Paint<'_>, rect: Rect, icon: &str, path: &str, px: u32) {
    if !draw_picture(paint, rect, path, px) {
        widgets::device_icon(paint, rect, glyph_of(icon), true);
    }
}

pub(super) fn draw_picture(paint: &mut widgets::Paint<'_>, rect: Rect, path: &str, px: u32) -> bool {
    if path.is_empty() {
        return false;
    }
    // custom_glyph_rgba centres the source on a square canvas at this scale.
    let key = image_key(path, px);
    let dest = rect.fit(px, px);
    if paint::image(paint.target, key, &[], 0, 0, dest, 1.0) {
        return true;
    }
    // An unavailable image should not cause a filesystem read on every animation frame.
    thread_local! {
        static FAILED:std::cell::RefCell<Vec<(u64,Instant)>>=const {std::cell::RefCell::new(Vec::new())};
    }
    let skip = FAILED.with(|slot| {
        let mut misses = slot.borrow_mut();
        misses.retain(|(_, at)| at.elapsed() < Duration::from_secs(3));
        misses.iter().any(|&(id, _)| id == key)
    });
    if skip {
        return false;
    }
    let Ok(image) = crate::icon::custom_glyph_rgba(Path::new(path), px) else {
        FAILED.with(|slot| slot.borrow_mut().push((key, Instant::now())));
        return false;
    };
    paint::image(paint.target, key, image.as_raw(), image.width(), image.height(), dest, 1.)
}

/// Identity of a rendered icon. Hashed instead of formatted: this runs once per
/// card per frame and the old `format!("{path}#{px}")` allocated a string each
/// time. FNV-1a is used so the value does not depend on the std hasher seed.
pub(super) fn image_key(path: &str, px: u32) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.as_bytes().iter().chain(px.to_le_bytes().iter()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub(super) fn preview_color(text: &str) -> Option<[u8; 3]> {
    let text = text.trim().trim_start_matches('#').to_ascii_uppercase();
    if text.is_empty() || !text.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    let expanded = if text.len() == 3 {
        text.chars().flat_map(|ch| [ch, ch]).collect::<String>()
    } else if text.len() == 6 {
        text
    } else {
        return None;
    };
    let value = u32::from_str_radix(&expanded, 16).ok()?;
    Some([(value >> 16) as u8, (value >> 8) as u8, value as u8])
}

pub(super) fn glyph_of(kind: &str) -> Glyph {
    match kind {
        "keyboard" => Glyph::Keyboard,
        "headphone" => Glyph::Headphone,
        "gamepad" => Glyph::Gamepad,
        "custom" => Glyph::Custom,
        _ => Glyph::Mouse,
    }
}

pub(super) fn paint_caption(raw: isize, bg: [u8; 3], ink: [u8; 3]) {
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    let caption = COLORREF(u32::from(bg[2]) << 16 | u32::from(bg[1]) << 8 | u32::from(bg[0]));
    let text = COLORREF(u32::from(ink[2]) << 16 | u32::from(ink[1]) << 8 | u32::from(ink[0]));
    // SAFETY: both colors outlive the call. 35 and 36 are DWMWA_CAPTION_COLOR and DWMWA_TEXT_COLOR.
    unsafe {
        let _bar =
            DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(35), &caption as *const COLORREF as *const core::ffi::c_void, 4);
        let _ink = DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(36), &text as *const COLORREF as *const core::ffi::c_void, 4);
        let _border =
            DwmSetWindowAttribute(hwnd, DWMWINDOWATTRIBUTE(34), &caption as *const COLORREF as *const core::ffi::c_void, 4);
    }
}

pub(super) fn hex_color(color: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", color[0], color[1], color[2])
}

pub(super) fn read_appearance(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

fn motion_preference(value: &Value) -> bool {
    value.get("gauge_motion").and_then(Value::as_bool).unwrap_or(true)
}

pub(super) fn cached_tray_style(cache: &Value) -> TrayStyle {
    serde_json::from_value(cache["tray_style"].clone()).unwrap_or_default()
}

pub(crate) fn tray_style(directory: &Path) -> TrayStyle {
    cached_tray_style(&read_appearance(&directory.join("ui-cache.json")))
}

pub(super) fn load_theme(value: &Value) -> (ThemeMode, [u8; 3], GaugeStyle, bool) {
    let mode = match value.get("theme").and_then(Value::as_str).unwrap_or("system") {
        "light" => ThemeMode::Light,
        "dark" => ThemeMode::Dark,
        _ => ThemeMode::System,
    };
    let accent = value
        .get("accent")
        .and_then(Value::as_array)
        .and_then(|items| {
            let r = items.first().and_then(Value::as_u64)?;
            let g = items.get(1).and_then(Value::as_u64)?;
            let b = items.get(2).and_then(Value::as_u64)?;
            Some([u8::try_from(r).ok()?, u8::try_from(g).ok()?, u8::try_from(b).ok()?])
        })
        .unwrap_or(ACCENTS[0].0);
    let style = devices::STYLES
        .iter()
        .find(|(_, key, _)| value.get("gauge").and_then(Value::as_str) == Some(*key))
        .map(|&(style, _, _)| style)
        .unwrap_or_default();
    (mode, accent, style, motion_preference(value))
}

impl Shell {
    pub(super) fn theme_settled(&self) -> bool {
        let id = TrackId::new(THEME_ID, CH_LIGHT);
        (self.anim.get(id) - self.anim.goal(id)).abs() <= 0.02
    }

    pub(super) fn save_theme(&self) {
        let mode = match self.theme.mode {
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
            ThemeMode::System => "system",
        };
        let value = json!({
            "theme": mode,
            "accent": self.theme.accent,
            "custom_colors": self.custom_colors,
            "gauge": devices::STYLES.iter().find(|(style,_,_)|*style==self.gauges.style).map(|(_,key,_)|key),
            "gauge_motion": self.gauges.animate,
            "tray_style":self.tray_style,
        });
        if let Ok(text) = serde_json::to_string_pretty(&value) {
            let _wrote = std::fs::write(&self.cache_path, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::image_key;

    #[test]
    fn image_key_is_stable_and_separates_scales() {
        // Fixed FNV-1a so a cached bitmap can be found again after a restart,
        // and a different pixel size must never reuse the same entry.
        let key = image_key("C:\\icons\\mouse.png", 24);
        assert_eq!(key, image_key("C:\\icons\\mouse.png", 24));
        assert_ne!(key, image_key("C:\\icons\\mouse.png", 32));
        assert_ne!(key, image_key("C:\\icons\\mouse.ico", 24));
        // A real path must never hash to zero, which is the "no image" key.
        assert_ne!(key, 0);
    }
}
