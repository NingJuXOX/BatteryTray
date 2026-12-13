//! Shared geometry and colour math.
//!
//! Colour mixing matches the studio window: channels lerp in 8-bit space and
//! round, so a theme cross-fade does not drift from shell_ui.

/// Logical rectangle in device-independent pixels (96 DPI).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }

    pub fn inset(self, pad: f32) -> Self {
        Self {
            x: self.x + pad,
            y: self.y + pad,
            w: (self.w - pad * 2.0).max(0.0),
            h: (self.h - pad * 2.0).max(0.0),
        }
    }

    pub fn center(self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// True when the rectangle misses the vertical band entirely.
    pub fn misses_y(self, top: f32, bottom: f32) -> bool {
        self.bottom() < top || self.y > bottom
    }
}

/// Smoothstep used by the studio focus ring and page fade.
pub fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Channel lerp. t is clamped. Matches shell_ui mix.
pub fn mix(from: [u8; 3], to: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    [0, 1, 2].map(|index| {
        (f32::from(from[index]) + (f32::from(to[index]) - f32::from(from[index])) * t).round() as u8
    })
}

/// Relative luminance in 0..1, enough to pick ink on a custom accent.
pub fn luma(rgb: [u8; 3]) -> f32 {
    (0.2126 * f32::from(rgb[0]) + 0.7152 * f32::from(rgb[1]) + 0.0722 * f32::from(rgb[2])) / 255.0
}

/// White on dark accents, slate on light ones. Amber needs the dark ink.
pub fn ink_on(rgb: [u8; 3]) -> [u8; 3] {
    if luma(rgb) > 0.62 {
        [0x17, 0x22, 0x31]
    } else {
        [0xff, 0xff, 0xff]
    }
}

/// Keeps a popup inside `bounds`.
/// `below` prefers under the anchor and flips above when that would leave the window.
/// Otherwise it sits beside the anchor, then below, then above.
pub fn place_popup(anchor: Rect, width: f32, height: f32, bounds: Rect, below: bool) -> Rect {
    let margin = 8.0;
    let min_x = bounds.x + margin;
    let max_x = (bounds.right() - width - margin).max(min_x);
    let min_y = bounds.y + margin;
    let max_y = (bounds.bottom() - height - margin).max(min_y);
    let right_x = anchor.right() + margin;
    let below_y = anchor.bottom() + margin;
    let above_y = anchor.y - height - margin;
    let fits_right = right_x + width <= bounds.right() - margin;
    let fits_below = below_y + height <= bounds.bottom() - margin;
    let fits_above = above_y >= bounds.y + margin;
    let (x, y) = if below {
        if fits_below || !fits_above {
            (anchor.x, below_y)
        } else {
            (anchor.x, above_y)
        }
    } else if fits_right {
        (right_x, anchor.y + (anchor.h - height) * 0.5)
    } else if fits_below {
        (anchor.x, below_y)
    } else if fits_above {
        (anchor.x, above_y)
    } else {
        (anchor.x, below_y)
    };
    Rect::new(x.clamp(min_x, max_x), y.clamp(min_y, max_y), width, height)
}

pub fn physical(dip: f32, dpi: u32) -> i32 {
    (dip * dpi.max(96) as f32 / 96.0).round() as i32
}

pub fn to_dip(px: i32, dpi: u32) -> f32 {
    px as f32 * 96.0 / dpi.max(96) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_endpoints_and_midpoint() {
        assert_eq!(mix([0, 0, 0], [100, 50, 0], 0.0), [0, 0, 0]);
        assert_eq!(mix([0, 0, 0], [100, 50, 0], 1.0), [100, 50, 0]);
        assert_eq!(mix([0, 0, 0], [100, 50, 0], 0.5), [50, 25, 0]);
    }

    #[test]
    fn smoothstep_anchors() {
        assert!((smoothstep(0.0) - 0.0).abs() < 1e-6);
        assert!((smoothstep(1.0) - 1.0).abs() < 1e-6);
        assert!((smoothstep(0.5) - 0.5).abs() < 1e-6);
        assert!(smoothstep(-1.0) == 0.0);
        assert!(smoothstep(2.0) == 1.0);
    }

    #[test]
    fn amber_uses_dark_ink_green_uses_white() {
        assert_eq!(ink_on([0xe6, 0xa1, 0x5c]), [0x17, 0x22, 0x31]);
        assert_eq!(ink_on([0x2f, 0x9e, 0x5b]), [0xff, 0xff, 0xff]);
    }

    #[test]
    fn dip_roundtrip_at_150_percent() {
        let dpi = 144;
        let px = physical(100.0, dpi);
        assert_eq!(px, 150);
        assert!((to_dip(px, dpi) - 100.0).abs() < 0.01);
    }

    #[test]
    fn popup_flips_above_the_window_edge() {
        let bounds = Rect::new(0.0, 0.0, 400.0, 300.0);
        let anchor = Rect::new(40.0, 250.0, 80.0, 32.0);
        let placed = place_popup(anchor, 188.0, 120.0, bounds, true);
        assert!(placed.bottom() <= bounds.bottom() - 8.0);
        assert!(placed.y < anchor.y);
    }

    #[test]
    fn tooltip_sits_beside_when_there_is_room() {
        let bounds = Rect::new(0.0, 0.0, 800.0, 600.0);
        let anchor = Rect::new(28.0, 200.0, 132.0, 34.0);
        let placed = place_popup(anchor, 196.0, 32.0, bounds, false);
        assert!(placed.x >= anchor.right());
        assert!(placed.bottom() <= bounds.bottom());
    }

    #[test]
    fn contains_is_half_open() {
        let rect = Rect::new(10.0, 20.0, 30.0, 40.0);
        assert!(rect.contains(10.0, 20.0));
        assert!(!rect.contains(40.0, 20.0));
        assert!(!rect.contains(10.0, 60.0));
    }
}
