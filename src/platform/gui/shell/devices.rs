//! Declarative "设备" page.
//!
//! Ui lays out rows, owns card hit-testing/hover motion and page scrolling.
//! Device artwork and the battery gauge remain product-rendered custom leaves.
use super::*;
use ningora::interact::Visual;
use ningora::ui::View;

const CARD_H: f32 = 160.0;
const CARD_W: f32 = CARD_H + 132.0;
const PAD: f32 = 12.0;

/// Both pages reuse the same square bitmap at the current scale.
pub(super) fn artwork_px(dpi: u32) -> u32 {
    (((CARD_H - 2.0 * PAD) * dpi as f32 / 96.0).round() as u32).clamp(96, 256)
}

impl Shell {
    pub(super) fn devices_view(&self, origin: Rect) -> View<UiMessage> {
        const GAP: f32 = 16.0;
        let cards = &self.state.cards;
        if cards.is_empty() {
            return View::column()
                .padding_xy(0.0, 24.0)
                .gap(20.0)
                .child(View::text("还没有设备。"))
                .child(
                    View::primary_button("接入一台", UiMessage::Activate(ID_ADD))
                        .key("devices-empty-add")
                        .width(128.0)
                        .height(38.0),
                );
        }
        let columns = (((origin.w + GAP) / (CARD_W + GAP)) as usize).max(1);
        let mut root = View::column().width_percent(100.0).padding_xy(0.0, 8.0).gap(GAP);
        for start in (0..cards.len()).step_by(columns) {
            let row = View::row().height(CARD_H).gap(GAP);
            let range = start..(start + columns).min(cards.len());
            root = root.child(row.children(range.map(|i| self.device_card(i, origin))));
        }
        root
    }

    fn device_card(&self, index: usize, origin: Rect) -> View<UiMessage> {
        let state = Rc::clone(&self.state);
        let card = &self.state.cards[index];
        let key = &card.device.key;
        let name = &card.device.name;
        let charging = card.charging;
        let px = artwork_px(self.dpi);
        let accessible_name = match card.percent {
            Some(level) => format!("{name}，电量 {level}%{}", if charging { "，正在充电" } else { "" }),
            None => format!("{name}，电量未知"),
        };
        let renderer = move |paint: &mut widgets::Paint<'_>, rect: Rect, visual: Visual| {
            if !overlaps(rect, origin) {
                return;
            }
            let card = &state.cards[index];
            let device = &card.device;
            let (pad, text_w, border) = (PAD, 108.0, 1.0);
            paint::fill(paint.target, rect, 16.0, mix(paint.palette.line, paint.palette.accent, visual.hover), 1.0);
            paint::fill(paint.target, rect.inset(border), 16.0 - border, paint.palette.card, 1.0);
            paint::clip_push(paint.target, rect);
            let icon_box = Rect::new(rect.x + pad, rect.y + pad, rect.w - 2.0 * pad - 12.0 - text_w, rect.h - 2.0 * pad);
            draw_art(paint, icon_box, &device.icon, &device.icon_path, px);
            paint::clip_pop(paint.target);
            let tx = icon_box.right() + 12.0;
            widgets::heading(paint, Rect::new(tx, rect.y + pad, text_w + 12.0, 22.0), &device.name);
            widgets::battery_vertical(
                paint,
                Rect::new(tx, rect.y + pad + 34.0, text_w + 12.0, rect.h - 2.0 * pad - 46.0),
                card.percent,
                charging,
            );
        };
        View::custom(CARD_W, CARD_H, renderer)
            .key(format!("device-{key}"))
            .accessible_name(accessible_name)
            .accessible_description("打开这台设备的设置")
            .on_click(UiMessage::SelectDevice(key.clone()))
    }
}
