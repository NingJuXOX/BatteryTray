//! Painting for the "设置" (settings) page.
//!
//! Theme/accent, interval and low-battery numeric rows with inline editing,
//! autostart, notifications and about/update rows. Paint collects hit regions;
//! state changes are applied through `Shell::call` -> `studio`.
use super::*;

impl Shell {
    pub(super) fn paint_settings(&mut self, paint: &mut P<'_>, origin: Rect) {
        let card = Rect::new(origin.x, origin.y, origin.w, origin.h.max(120.0));
        paint::fill(paint.target, card, 16.0, paint.palette.card, 1.0);
        paint::clip_push(paint.target, card);
        let left = origin.x + 28.0;
        let mut y = origin.y + 20.0 - self.scroll.offset;
        y = self.paint_theme_rows(paint, origin, left, y);
        y = self.paint_interval_row(paint, origin, left, y);
        y = self.paint_low_row(paint, origin, left, y);
        y = self.paint_autostart_row(paint, origin, left, y);
        y = self.paint_notify_row(paint, origin, left, y);
        y = self.paint_about_row(paint, left, y);
        paint::clip_pop(paint.target);
        self.scroll
            .set_max((y + self.scroll.offset + 24.0 - origin.bottom()).max(0.0));
        self.clear_areas();
    }

    /// Appearance mode and accent colour rows.
    pub(super) fn paint_theme_rows(&mut self, paint: &mut P<'_>, origin: Rect, left: f32, mut y: f32) -> f32 {
        self.settings_row(paint, left, y, origin.w - 56.0, "外观", "跟随系统，或固定深色、浅色。");
        y += 62.0;
        let modes = [
            ("跟随系统", ID_THEME, self.theme.mode == ThemeMode::System),
            ("深色", ID_THEME + 2, self.theme.mode == ThemeMode::Dark),
            ("浅色", ID_THEME + 1, self.theme.mode == ThemeMode::Light),
        ];
        self.choice_row(paint, left, y, 126.0, 116.0, &modes);
        y += 64.0;
        self.settings_row(paint, left, y, origin.w - 56.0, "主题色", "默认绿色。不写入设备配置。");
        y += 62.0;
        let accents: Vec<(&str, u32, bool)> = ACCENTS
            .iter()
            .take(3)
            .enumerate()
            .map(|(offset, accent)| (accent.1, ID_ACCENT + offset as u32, self.theme.accent == accent.0))
            .collect();
        self.choice_row(paint, left, y, 100.0, 90.0, &accents);
        field(paint, self, Rect::new(left + 310.0, y, 110.0, 38.0), &self.accent_text, "1B6B4A", ID_ACCENT_HEX);
        if let Some(color) = preview_color(&self.accent_text) {
            widgets::frame(paint, Rect::new(left + 428.0, y + 5.0, 28.0, 28.0), 6.0, paint.palette.line, 1.0, 1.0, color, 1.0);
        }
        y + 64.0
    }

    /// A row of mutually exclusive choice buttons; the selected one is Primary.
    fn choice_row(&mut self, paint: &mut P<'_>, left: f32, y: f32, step: f32, w: f32, options: &[(&str, u32, bool)]) {
        for (offset, (label, id, on)) in options.iter().enumerate() {
            btn(
                paint,
                self,
                Rect::new(left + offset as f32 * step, y, w, 38.0),
                label,
                if *on { Role::Primary } else { Role::Subtle },
                *id,
            );
        }
    }

    /// A row with a number field and its own apply button, right aligned.
    pub(super) fn paint_number_row(&mut self, paint: &mut P<'_>, origin: Rect, left: f32, y: f32, row: &NumberRow<'_>) {
        self.settings_row(paint, left, y, origin.w - 220.0, row.label, row.hint);
        let field_x = origin.right() - 196.0;
        field(paint, self, Rect::new(field_x, y + 8.0, 88.0, 34.0), row.text, row.placeholder, row.id);
        btn(paint, self, Rect::new(field_x + 96.0, y + 8.0, 72.0, 34.0), "应用", Role::Primary, row.apply);
    }

    pub(super) fn paint_interval_row(&mut self, paint: &mut P<'_>, origin: Rect, left: f32, y: f32) -> f32 {
        let text = self.interval_text.clone();
        let row = NumberRow {
            label: "刷新间隔",
            hint: "自己填秒数，30 到 1800 之间。托盘按它读设备。",
            text: &text,
            placeholder: "60",
            id: ID_INTERVAL,
            apply: ID_INTERVAL_APPLY,
        };
        self.paint_number_row(paint, origin, left, y, &row);
        y + 78.0
    }

    pub(super) fn paint_low_row(&mut self, paint: &mut P<'_>, origin: Rect, left: f32, y: f32) -> f32 {
        let text = self.low_text.clone();
        let row = NumberRow {
            label: "全局低电量",
            hint: "仍写入配置。托盘提醒用的是每台设备自己的阈值。",
            text: &text,
            placeholder: "20",
            id: ID_LOW,
            apply: ID_LOW_APPLY,
        };
        self.paint_number_row(paint, origin, left, y, &row);
        y + 78.0
    }

    pub(super) fn paint_autostart_row(&mut self, paint: &mut P<'_>, origin: Rect, left: f32, y: f32) -> f32 {
        let row = Rect::new(left, y, origin.right() - left - 28.0, 48.0);
        switch_row(self, paint, row, "开机自启", &autostart_hint(&self.autostart), ID_AUTOSTART, self.autostart == "enabled");
        y + 72.0
    }

    pub(super) fn paint_notify_row(&mut self, paint: &mut P<'_>, origin: Rect, left: f32, y: f32) -> f32 {
        let row = Rect::new(left, y, origin.right() - left - 28.0, 48.0);
        switch_row(self, paint, row, "通知", "低电量、设备接入与断开时弹系统通知。", ID_NOTIFY, self.notify);
        y + 72.0
    }

    /// Version line plus the shortcut buttons at the bottom of the page.
    pub(super) fn paint_about_row(&mut self, paint: &mut P<'_>, left: f32, y: f32) -> f32 {
        self.settings_row(paint, left, y, 620.0, &format!("关于 {}", self.version), "");
        if !self.update_hint.is_empty() {
            widgets::muted(paint, Rect::new(left + 120.0, y + 2.0, 460.0, 22.0), &self.update_hint);
        }
        let y = y + 26.0;
        btn(paint, self, Rect::new(left, y, 140.0, 36.0), "打开项目主页", Role::Subtle, ID_OPEN_PROJECT);
        btn(paint, self, Rect::new(left + 152.0, y, 116.0, 36.0), "打开日志", Role::Subtle, ID_OPEN_LOG);
        btn(paint, self, Rect::new(left + 280.0, y, 116.0, 36.0), "检查更新", Role::Subtle, ID_UPDATE);
        if self.update_new {
            btn(paint, self, Rect::new(left + 408.0, y, 132.0, 36.0), "下载新版本", Role::Primary, ID_OPEN_RELEASE);
        }
        y + 70.0
    }

    pub(super) fn settings_row(&self, paint: &mut P<'_>, x: f32, y: f32, w: f32, title: &str, body: &str) {
        widgets::setting_row(paint, Rect::new(x, y, w, 48.0), title, body);
    }

    pub(super) fn edit_field(&mut self, ch: char) {
        if self.focus_field == ID_PROTOCOL {
            self.edit.insert(&mut self.protocol, ch);
            return;
        }
        if self.focus_field == ID_ACCENT_HEX && !ch.is_ascii_hexdigit() {
            return;
        }
        if self.focus_field == ID_NAME {
            self.name_auto = false;
        }
        let text = match self.focus_field {
            ID_NAME => &mut self.name,
            ID_INTERVAL => &mut self.interval_text,
            ID_LOW => &mut self.low_text,
            ID_ACCENT_HEX => &mut self.accent_text,
            _ => return,
        };
        if matches!(self.focus_field, ID_INTERVAL | ID_LOW) && !ch.is_ascii_digit() {
            return;
        }
        if self.focus_field == ID_ACCENT_HEX && text.chars().count() >= 6 {
            return;
        }
        self.caret = widgets::caret_insert(text, self.caret, ch);
        if self.focus_field == ID_ACCENT_HEX {
            self.apply_accent_hex();
        }
    }

    pub(super) fn apply_accent_hex(&mut self) {
        let text = self.accent_text.trim().trim_start_matches('#').to_ascii_uppercase();
        if text.len() != 6 || !text.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return;
        }
        let Ok(value) = u32::from_str_radix(&text, 16) else {
            return;
        };
        self.theme.accent = [(value >> 16) as u8, (value >> 8) as u8, value as u8];
        self.theme.sync(&mut self.anim);
        save_theme(&self.cache_path, &self.theme);
    }

    pub(super) fn backspace_field(&mut self) {
        if self.focus_field == ID_PROTOCOL {
            self.edit.backspace(&mut self.protocol);
            return;
        }
        if self.focus_field == ID_NAME {
            self.name_auto = false;
        }
        let text = match self.focus_field {
            ID_NAME => &mut self.name,
            ID_INTERVAL => &mut self.interval_text,
            ID_LOW => &mut self.low_text,
            ID_ACCENT_HEX => &mut self.accent_text,
            _ => return,
        };
        self.caret = widgets::caret_backspace(text, self.caret);
        if self.focus_field == ID_ACCENT_HEX {
            self.apply_accent_hex();
        }
    }
}
