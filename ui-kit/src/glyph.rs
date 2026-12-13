//! Built-in device silhouettes. The tray icon and the studio cards both call
//! these functions, so a mouse still reads as the same outline in both places.
//!
//! No image crate: callers that want an RgbaImage wrap the bytes themselves.

#[derive(Clone)]
pub struct Coverage {
    size: usize,
    scale: usize,
    values: Vec<u8>,
}

impl Coverage {
    pub fn new(size: usize, scale: usize) -> Self {
        let samples = size * scale;
        Self {
            size,
            scale,
            values: vec![0; samples * samples],
        }
    }

    fn set_span(&mut self, row: i32, x0: f64, x1: f64, value: u8) {
        let samples = self.size * self.scale;
        if row < 0 || row >= samples as i32 {
            return;
        }
        let start = ((x0 * self.scale as f64 - 0.5).ceil() as i32).clamp(0, samples as i32);
        let end = ((x1 * self.scale as f64 - 0.5).ceil() as i32).clamp(0, samples as i32);
        if end <= start {
            return;
        }
        let offset = row as usize * samples;
        for x in start..end {
            self.values[offset + x as usize] = value;
        }
    }

    pub fn rounded_rect(
        &mut self,
        cx: f64,
        cy: f64,
        width: f64,
        height: f64,
        radius: f64,
        erase: bool,
    ) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let left = cx - width / 2.0;
        let right = cx + width / 2.0;
        let top = cy - height / 2.0;
        let bottom = cy + height / 2.0;
        let radius = radius.max(0.0).min(width / 2.0).min(height / 2.0);
        let start = ((top * self.scale as f64 - 0.5).ceil() as i32).max(0);
        let end =
            ((bottom * self.scale as f64 - 0.5).ceil() as i32).min((self.size * self.scale) as i32);
        for row in start..end {
            let y = (row as f64 + 0.5) / self.scale as f64;
            let inset = if y < top + radius {
                let dy = top + radius - y;
                radius - (radius * radius - dy * dy).max(0.0).sqrt()
            } else if y > bottom - radius {
                let dy = y - (bottom - radius);
                radius - (radius * radius - dy * dy).max(0.0).sqrt()
            } else {
                0.0
            };
            self.set_span(row, left + inset, right - inset, u8::from(!erase));
        }
    }

    pub fn upper_ring(&mut self, cx: f64, cy: f64, outer: f64, inner: f64) {
        let start = (((cy - outer) * self.scale as f64 - 0.5).ceil() as i32).max(0);
        let end =
            ((cy * self.scale as f64 - 0.5).ceil() as i32).min((self.size * self.scale) as i32);
        for row in start..end {
            let y = (row as f64 + 0.5) / self.scale as f64;
            let dy = cy - y;
            if !(0.0..=outer).contains(&dy) {
                continue;
            }
            let outer_half = (outer * outer - dy * dy).max(0.0).sqrt();
            if dy < inner {
                let inner_half = (inner * inner - dy * dy).max(0.0).sqrt();
                self.set_span(row, cx - outer_half, cx - inner_half, 1);
                self.set_span(row, cx + inner_half, cx + outer_half, 1);
            } else {
                self.set_span(row, cx - outer_half, cx + outer_half, 1);
            }
        }
    }

    pub fn polygon(&mut self, points: &[(f64, f64)]) {
        if points.len() < 3 {
            return;
        }
        let min_y = points
            .iter()
            .map(|point| point.1)
            .fold(f64::INFINITY, f64::min);
        let max_y = points
            .iter()
            .map(|point| point.1)
            .fold(f64::NEG_INFINITY, f64::max);
        let start = ((min_y * self.scale as f64 - 0.5).ceil() as i32).max(0);
        let end =
            ((max_y * self.scale as f64 - 0.5).ceil() as i32).min((self.size * self.scale) as i32);
        for row in start..end {
            let y = (row as f64 + 0.5) / self.scale as f64;
            let mut crossings = Vec::new();
            for index in 0..points.len() {
                let (x1, y1) = points[index];
                let (x2, y2) = points[(index + 1) % points.len()];
                if (y1 > y) != (y2 > y) {
                    crossings.push(x1 + (y - y1) * (x2 - x1) / (y2 - y1));
                }
            }
            crossings.sort_by(f64::total_cmp);
            for pair in crossings.chunks_exact(2) {
                self.set_span(row, pair[0], pair[1], 1);
            }
        }
    }

    pub fn alpha(&self, x: usize, y: usize) -> f64 {
        let mut count = 0_u32;
        for sy in 0..self.scale {
            for sx in 0..self.scale {
                count += u32::from(
                    self.values
                        [(y * self.scale + sy) * self.size * self.scale + x * self.scale + sx],
                );
            }
        }
        f64::from(count) / (self.scale * self.scale) as f64
    }
}

pub fn draw_shape(
    coverage: &mut Coverage,
    kind: &str,
    size: usize,
    glyph_top: f64,
    glyph_height: f64,
) {
    let cx = size as f64 / 2.0;
    match kind {
        "headphone" => {
            coverage.upper_ring(
                cx,
                glyph_top + 0.54 * glyph_height,
                0.46 * glyph_height,
                0.34 * glyph_height,
            );
            for sign in [-1.0, 1.0] {
                coverage.rounded_rect(
                    cx + sign * 0.36 * glyph_height,
                    glyph_top + 0.72 * glyph_height,
                    0.30 * glyph_height,
                    0.44 * glyph_height,
                    0.15 * glyph_height,
                    false,
                );
            }
        }
        "keyboard" => {
            let h = glyph_height;
            let body_w = 0.92 * h;
            let body_h = 0.56 * h;
            let body_y = glyph_top + 0.50 * h;
            coverage.rounded_rect(cx, body_y, body_w, body_h, 0.10 * h, false);
            let key = 0.105 * h;
            let inset = 0.075 * h;
            let left = cx - body_w / 2.0 + inset + key / 2.0;
            let right = cx + body_w / 2.0 - inset - key / 2.0;
            let step = (right - left) / 3.0;
            let key_y = body_y - body_h / 2.0 + inset + key / 2.0;
            for column in 0..4 {
                coverage.rounded_rect(
                    left + column as f64 * step,
                    key_y,
                    key,
                    key,
                    key * 0.28,
                    true,
                );
            }
            let bar_h = key * 0.72;
            let bar_y = body_y + body_h / 2.0 - inset - bar_h / 2.0;
            let mid_y = (key_y + bar_y) / 2.0;
            for column in 0..4 {
                coverage.rounded_rect(
                    left + column as f64 * step,
                    mid_y,
                    key * 0.92,
                    key * 0.92,
                    key * 0.26,
                    true,
                );
            }
            coverage.rounded_rect(cx, bar_y, body_w * 0.48, bar_h, bar_h * 0.4, true);
        }
        "gamepad" => {
            let h = glyph_height;
            let body_y = glyph_top + 0.40 * h;
            coverage.rounded_rect(cx, body_y, 0.84 * h, 0.40 * h, 0.15 * h, false);
            let grip_y = glyph_top + 0.60 * h;
            for sign in [-1.0, 1.0] {
                coverage.rounded_rect(
                    cx + sign * 0.28 * h,
                    grip_y,
                    0.30 * h,
                    0.44 * h,
                    0.13 * h,
                    false,
                );
            }
            let stick = 0.12 * h;
            coverage.rounded_rect(cx - 0.15 * h, body_y, stick, stick, stick / 2.0, true);
            let button = 0.068 * h;
            let face_x = cx + 0.16 * h;
            let spread = 0.085 * h;
            for (dx, dy) in [(0.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)] {
                coverage.rounded_rect(
                    face_x + dx * spread,
                    body_y + dy * spread,
                    button,
                    button,
                    button / 2.0,
                    true,
                );
            }
        }
        _ => {
            let body_w = 0.62 * glyph_height;
            coverage.rounded_rect(
                cx,
                glyph_top + 0.48 * glyph_height,
                body_w,
                0.96 * glyph_height,
                0.27 * glyph_height,
                false,
            );
            coverage.rounded_rect(
                cx,
                glyph_top + 0.21 * glyph_height,
                (0.13 * glyph_height).max(0.9),
                (0.26 * glyph_height).max(1.6),
                0.45,
                true,
            );
            coverage.rounded_rect(
                cx,
                glyph_top + 0.40 * glyph_height,
                body_w * 0.92,
                (0.055 * glyph_height).max(0.55),
                0.25,
                true,
            );
        }
    }
}

fn raster(kind: &str, size: u32, top_ratio: f64, height_ratio: f64) -> (usize, Coverage) {
    let size = size.clamp(8, 256) as usize;
    let mut shape = Coverage::new(size, 4);
    let top = (size as f64 * top_ratio).max(0.3);
    let height = (size as f64 * height_ratio).max(4.0);
    draw_shape(&mut shape, kind, size, top, height);
    (size, shape)
}

/// Straight RGBA of the silhouette only, without a battery bar.
pub fn device_glyph_rgba(kind: &str, size: u32, color: [u8; 3]) -> (u32, Vec<u8>) {
    let (size, shape) = raster(kind, size, 0.04, 0.88);
    let mut bytes = vec![0_u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let alpha = (shape.alpha(x, y) * 255.0).round() as u8;
            let index = (y * size + x) * 4;
            bytes[index] = color[0];
            bytes[index + 1] = color[1];
            bytes[index + 2] = color[2];
            bytes[index + 3] = alpha;
        }
    }
    (size as u32, bytes)
}

/// Alpha mask of device_glyph_rgba, one byte per pixel.
pub fn glyph_alpha(kind: &str, size: u32) -> Vec<u8> {
    let (size, shape) = raster(kind, size, 0.04, 0.88);
    let mut alpha = vec![0_u8; size * size];
    for y in 0..size {
        for x in 0..size {
            alpha[y * size + x] = (shape.alpha(x, y) * 255.0).round() as u8;
        }
    }
    alpha
}
