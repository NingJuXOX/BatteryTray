//! Fluent palette taken from the studio window.
//!
//! Dark values are the Fluent 2 neutral ramp. Light values are the cool blue-white
//! the studio uses instead of warm grey. Accent is the only user-owned colour;
//! ink on that accent flips when the swatch is light (amber).

use crate::anim::AnimationManager;
use crate::anim::{
    Motion, TrackId, CH_ACCENT_B, CH_ACCENT_G, CH_ACCENT_R, CH_LIGHT, THEME, THEME_ID,
};
use crate::geom::{ink_on, mix};

/// Settings-page swatches, plus three more so a custom accent is obvious in the gallery.
pub const ACCENTS: [([u8; 3], &str); 6] = [
    ([0x2f, 0x9e, 0x5b], "绿"),
    ([0x3b, 0x82, 0xf6], "蓝"),
    ([0xe6, 0xa1, 0x5c], "琥珀"),
    ([0x8b, 0x5c, 0xf6], "紫"),
    ([0x14, 0xb8, 0xa6], "青"),
    ([0xe1, 0x1d, 0x48], "红"),
];

pub const CONTROL_RADIUS: f32 = 6.0;
pub const CARD_RADIUS: f32 = 10.0;
pub const PILL_RADIUS: f32 = 999.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub bg: [u8; 3],
    pub rail: [u8; 3],
    pub card: [u8; 3],
    pub card_hover: [u8; 3],
    pub control: [u8; 3],
    pub control_hover: [u8; 3],
    pub text: [u8; 3],
    pub muted: [u8; 3],
    pub line: [u8; 3],
    pub accent: [u8; 3],
    pub accent_ink: [u8; 3],
    pub warn: [u8; 3],
    pub bad: [u8; 3],
    pub charge: [u8; 3],
    /// Shadow ink. Cool blue in light, black in dark. Same split as the studio.
    pub shadow: [u8; 3],
}

/// Theme goal. The painted palette is read back from AnimationManager.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub mode: ThemeMode,
    pub system_light: bool,
    pub accent: [u8; 3],
}

impl Theme {
    pub fn new(system_light: bool) -> Self {
        Self {
            mode: ThemeMode::System,
            system_light,
            accent: ACCENTS[0].0,
        }
    }

    pub fn wants_light(self) -> bool {
        match self.mode {
            ThemeMode::Light => true,
            ThemeMode::Dark => false,
            ThemeMode::System => self.system_light,
        }
    }

    /// Snap light and accent so the first frame does not fade in from black.
    pub fn snap(&self, anim: &mut AnimationManager) {
        anim.snap(
            TrackId::new(THEME_ID, CH_LIGHT),
            if self.wants_light() { 1.0 } else { 0.0 },
        );
        anim.snap(
            TrackId::new(THEME_ID, CH_ACCENT_R),
            f32::from(self.accent[0]),
        );
        anim.snap(
            TrackId::new(THEME_ID, CH_ACCENT_G),
            f32::from(self.accent[1]),
        );
        anim.snap(
            TrackId::new(THEME_ID, CH_ACCENT_B),
            f32::from(self.accent[2]),
        );
    }

    /// Push goals. Call once per frame before tick, or right after a user change.
    pub fn sync(&self, anim: &mut AnimationManager) {
        anim.set_goal(
            TrackId::new(THEME_ID, CH_LIGHT),
            if self.wants_light() { 1.0 } else { 0.0 },
            THEME,
        );
        let motion = Motion::Run {
            speed: 2125.0,
            snap: 2.0,
        };
        anim.set_goal(
            TrackId::new(THEME_ID, CH_ACCENT_R),
            f32::from(self.accent[0]),
            motion,
        );
        anim.set_goal(
            TrackId::new(THEME_ID, CH_ACCENT_G),
            f32::from(self.accent[1]),
            motion,
        );
        anim.set_goal(
            TrackId::new(THEME_ID, CH_ACCENT_B),
            f32::from(self.accent[2]),
            motion,
        );
    }

    pub fn palette(&self, anim: &AnimationManager) -> Palette {
        let t = anim.get(TrackId::new(THEME_ID, CH_LIGHT)).clamp(0.0, 1.0);
        let accent = [
            anim.get(TrackId::new(THEME_ID, CH_ACCENT_R))
                .round()
                .clamp(0.0, 255.0) as u8,
            anim.get(TrackId::new(THEME_ID, CH_ACCENT_G))
                .round()
                .clamp(0.0, 255.0) as u8,
            anim.get(TrackId::new(THEME_ID, CH_ACCENT_B))
                .round()
                .clamp(0.0, 255.0) as u8,
        ];
        blend(t, accent)
    }
}

pub fn dark_palette(accent: [u8; 3]) -> Palette {
    Palette {
        dark: true,
        bg: [0x20, 0x20, 0x20],
        rail: [0x1b, 0x1b, 0x1b],
        card: [0x2b, 0x2b, 0x2b],
        card_hover: [0x32, 0x32, 0x32],
        control: [0x3d, 0x3d, 0x3d],
        control_hover: [0x47, 0x47, 0x47],
        text: [0xff, 0xff, 0xff],
        muted: [0xc5, 0xc5, 0xc5],
        line: [0x3d, 0x3d, 0x3d],
        accent,
        accent_ink: ink_on(accent),
        warn: [0xfc, 0xd0, 0x4d],
        bad: [0xff, 0x99, 0x9c],
        charge: [0x6f, 0xd3, 0x8b],
        shadow: [0x00, 0x00, 0x00],
    }
}

pub fn light_palette(accent: [u8; 3]) -> Palette {
    Palette {
        dark: false,
        bg: [0xf2, 0xf6, 0xfc],
        rail: [0xe6, 0xee, 0xf8],
        card: [0xfa, 0xfd, 0xff],
        card_hover: [0xef, 0xf5, 0xfd],
        control: [0xf7, 0xfb, 0xff],
        control_hover: [0xe9, 0xf0, 0xfb],
        text: [0x17, 0x22, 0x31],
        muted: [0x51, 0x60, 0x74],
        line: [0xc8, 0xd6, 0xea],
        accent,
        accent_ink: ink_on(accent),
        warn: [0x9d, 0x5d, 0x00],
        bad: [0xc4, 0x2b, 0x1c],
        charge: [0x0f, 0x7b, 0x0f],
        shadow: [0x24, 0x38, 0x55],
    }
}

pub fn blend(t: f32, accent: [u8; 3]) -> Palette {
    let dark = dark_palette(accent);
    let light = light_palette(accent);
    if t <= 0.0 {
        return dark;
    }
    if t >= 1.0 {
        return light;
    }
    Palette {
        dark: t < 0.5,
        bg: mix(dark.bg, light.bg, t),
        rail: mix(dark.rail, light.rail, t),
        card: mix(dark.card, light.card, t),
        card_hover: mix(dark.card_hover, light.card_hover, t),
        control: mix(dark.control, light.control, t),
        control_hover: mix(dark.control_hover, light.control_hover, t),
        text: mix(dark.text, light.text, t),
        muted: mix(dark.muted, light.muted, t),
        line: mix(dark.line, light.line, t),
        accent,
        accent_ink: mix(dark.accent_ink, light.accent_ink, t),
        warn: mix(dark.warn, light.warn, t),
        bad: mix(dark.bad, light.bad, t),
        charge: mix(dark.charge, light.charge, t),
        shadow: mix(dark.shadow, light.shadow, t),
    }
}

/// Same bands as the tray: charging, under 20, under 60, otherwise accent.
pub fn level_color(palette: &Palette, percent: Option<u8>, charging: bool) -> [u8; 3] {
    if charging {
        return palette.charge;
    }
    match percent {
        Some(value) if value < 20 => palette.bad,
        Some(value) if value < 60 => palette.warn,
        Some(_) => palette.accent,
        None => palette.line,
    }
}

/// AppsUseLightTheme. Missing key means dark, matching the studio.
pub fn system_light() -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    let sub: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let name: Vec<u16> = "AppsUseLightTheme"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: both strings are NUL-terminated locals. data and size are valid outputs.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    status.is_ok() && data != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_match_studio_hex() {
        let accent = [0x2f, 0x9e, 0x5b];
        let dark = blend(0.0, accent);
        let light = blend(1.0, accent);
        assert_eq!(dark.bg, [0x20, 0x20, 0x20]);
        assert_eq!(dark.card, [0x2b, 0x2b, 0x2b]);
        assert_eq!(light.bg, [0xf2, 0xf6, 0xfc]);
        assert_eq!(light.card, [0xfa, 0xfd, 0xff]);
        assert_eq!(light.text, [0x17, 0x22, 0x31]);
        assert!(dark.dark);
        assert!(!light.dark);
    }

    #[test]
    fn mid_blend_is_between() {
        let mid = blend(0.5, [0x3b, 0x82, 0xf6]);
        assert!(mid.bg[0] > 0x20 && mid.bg[0] < 0xf2);
        assert_eq!(mid.accent, [0x3b, 0x82, 0xf6]);
    }

    #[test]
    fn level_bands() {
        let palette = dark_palette([0x2f, 0x9e, 0x5b]);
        assert_eq!(level_color(&palette, Some(10), false), palette.bad);
        assert_eq!(level_color(&palette, Some(40), false), palette.warn);
        assert_eq!(level_color(&palette, Some(80), false), palette.accent);
        assert_eq!(level_color(&palette, Some(10), true), palette.charge);
        assert_eq!(level_color(&palette, None, false), palette.line);
    }
}
