//! Modal dialog state, focus trapping, keyboard handling, and painting.

use super::{
    Shell, A11Y_DIALOG_CANCEL, A11Y_DIALOG_CONFIRM, A11Y_DIALOG_EXTRA, CH_HOVER, CH_PRESS, CH_REVEAL, ID_DELETE_CANCEL,
    ID_DELETE_CONFIRM, ID_DELETE_PLATE, ID_SAVE_CANCEL, ID_SAVE_FORCE, ID_SAVE_RETRY, ID_UPDATE_CANCEL, ID_UPDATE_OK,
    ID_UPDATE_PLATE, REVEAL, UPDATE_DIALOG_ID,
};
use ningora::anim::TrackId;
use ningora::geom::Rect;
use ningora::interact::{Hot, HotKind, Role};
use ningora::widgets;

/// Which modal overlay is on screen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DialogKind {
    Update,
    SaveUnread,
    SendQuery(bool),
    ConfirmRead,
    Delete,
}

impl Shell {
    pub(super) fn dialog_track(kind: DialogKind) -> TrackId {
        match kind {
            DialogKind::Update => TrackId::new(UPDATE_DIALOG_ID, CH_REVEAL),
            DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead => {
                TrackId::new(ID_SAVE_CANCEL, CH_REVEAL)
            }
            DialogKind::Delete => TrackId::new(ID_DELETE_CONFIRM, CH_REVEAL),
        }
    }

    /// Single source for the text painted by widgets::dialog and published
    /// to assistive technology, including the update excerpt length limit.
    pub(super) fn dialog_text(&self, kind: DialogKind) -> (&'static str, String) {
        match kind {
            DialogKind::Update => {
                // 只取 release 概述段（首段纯文本）；完整变更留在 release 页。
                let mut excerpt = self.update.body.split("\n\n").next().unwrap_or("").trim().replace('`', "");
                if excerpt.chars().count() > 140 {
                    excerpt = excerpt.chars().take(140).collect::<String>() + "…";
                }
                (
                    "发现新版本",
                    format!(
                        "发现新版本 {}，当前 {}。是否下载并安装更新？\n{}",
                        self.update.tag,
                        env!("CARGO_PKG_VERSION"),
                        excerpt
                    ),
                )
            }
            DialogKind::SaveUnread => {
                let mut reason = self.review_text.chars().take(42).collect::<String>();
                if self.review_text.chars().count() > 42 {
                    reason.push('…')
                }
                if !reason.is_empty() {
                    reason.push('\n')
                }
                ("试读未通过", format!("{reason}只能保存为停用设备，重新启用时需试读。"))
            }
            DialogKind::SendQuery(_) => ("确认发送自定义查询", self.review_text.clone()),
            DialogKind::ConfirmRead => ("确认设备电量", format!("{}\n接收器可能返回旧值。读数一致后再保存。", self.review_text)),
            DialogKind::Delete => {
                let name = self
                    .state
                    .cards
                    .iter()
                    .find(|card| Some(&card.device.key) == self.delete_key.as_ref())
                    .map_or("这台设备", |card| card.device.name.as_str());
                ("删除设备", format!("确定删除「{name}」吗？托盘图标会在下一次刷新时移除。"))
            }
        }
    }

    pub(super) fn open_dialog(&mut self, kind: DialogKind) {
        self.dialog = Some(kind);
        // The modal starts on its safe action, not on a destructive confirm.
        self.dialog_focus = Some(Self::dialog_cancel_id(kind));
        self.nav_focus = None;
        self.cancel_page_pointer();
        if self.hover != 0 {
            self.aim(self.hover, CH_HOVER, 0.0);
            self.hover = 0;
        }
        if self.press != 0 {
            self.aim(self.press, CH_PRESS, 0.0);
            self.press = 0;
        }
        self.anim.set_goal(Self::dialog_track(kind), 1.0, REVEAL);
    }

    pub(super) fn close_dialog(&mut self) {
        if let Some(kind) = self.dialog {
            self.dialog = None;
            self.delete_key = None;
            self.dialog_focus = None;
            self.anim.set_goal(Self::dialog_track(kind), 0.0, REVEAL);
        }
    }

    pub(super) fn dialog_layout(&self, kind: DialogKind) -> widgets::DialogLayout {
        widgets::dialog_layout(self.last_rect, self.dialog_reveal(kind), kind == DialogKind::SaveUnread)
    }

    pub(super) fn dialog_reveal(&self, kind: DialogKind) -> f32 {
        self.anim.get(Self::dialog_track(kind))
    }

    pub(super) fn dialog_plate_id(kind: DialogKind) -> u32 {
        match kind {
            DialogKind::Update => ID_UPDATE_PLATE,
            DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead => ID_SAVE_CANCEL,
            DialogKind::Delete => ID_DELETE_PLATE,
        }
    }

    pub(super) fn dialog_cancel_id(kind: DialogKind) -> u32 {
        match kind {
            DialogKind::Update => ID_UPDATE_CANCEL,
            DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead => ID_SAVE_CANCEL,
            DialogKind::Delete => ID_DELETE_CANCEL,
        }
    }

    /// Left-to-right visual order; Tab and Shift+Tab cycle only these actions.
    pub(super) fn dialog_actions(kind: DialogKind) -> &'static [u32] {
        match kind {
            DialogKind::Update => &[ID_UPDATE_CANCEL, ID_UPDATE_OK],
            DialogKind::SaveUnread => &[ID_SAVE_CANCEL, ID_SAVE_RETRY, ID_SAVE_FORCE],
            DialogKind::SendQuery(_) | DialogKind::ConfirmRead => &[ID_SAVE_CANCEL, ID_SAVE_FORCE],
            DialogKind::Delete => &[ID_DELETE_CANCEL, ID_DELETE_CONFIRM],
        }
    }

    pub(super) fn dialog_node_for(kind: DialogKind, action_id: u32) -> Option<u64> {
        match kind {
            DialogKind::Delete => match action_id {
                ID_DELETE_CONFIRM => Some(A11Y_DIALOG_CONFIRM),
                ID_DELETE_CANCEL => Some(A11Y_DIALOG_CANCEL),
                _ => None,
            },
            DialogKind::Update => match action_id {
                ID_UPDATE_OK => Some(A11Y_DIALOG_CONFIRM),
                ID_UPDATE_CANCEL => Some(A11Y_DIALOG_CANCEL),
                _ => None,
            },
            DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead => match action_id {
                ID_SAVE_FORCE => Some(A11Y_DIALOG_CONFIRM),
                ID_SAVE_CANCEL => Some(A11Y_DIALOG_CANCEL),
                ID_SAVE_RETRY if kind == DialogKind::SaveUnread => Some(A11Y_DIALOG_EXTRA),
                _ => None,
            },
        }
    }

    pub(super) fn dialog_action_for_node(&self, node: u64) -> Option<u32> {
        let kind = self.dialog?;
        let action_id = match node {
            A11Y_DIALOG_CONFIRM => match kind {
                DialogKind::Update => ID_UPDATE_OK,
                DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead => ID_SAVE_FORCE,
                DialogKind::Delete => ID_DELETE_CONFIRM,
            },
            A11Y_DIALOG_CANCEL => Self::dialog_cancel_id(kind),
            A11Y_DIALOG_EXTRA if kind == DialogKind::SaveUnread => ID_SAVE_RETRY,
            _ => return None,
        };
        (Self::dialog_node_for(kind, action_id) == Some(node)).then_some(action_id)
    }

    pub(super) fn dialog_key(&mut self, vk: u16, shift: bool) -> bool {
        let Some(kind) = self.dialog else {
            return false;
        };
        match vk {
            0x1B => {
                if matches!(kind, DialogKind::SaveUnread | DialogKind::SendQuery(_) | DialogKind::ConfirmRead) {
                    self.save_draft = None;
                }
                self.close_dialog();
            }
            0x09 => {
                let actions = Self::dialog_actions(kind);
                let current = actions.iter().position(|id| Some(*id) == self.dialog_focus).unwrap_or(0);
                let next = if shift {
                    (current + actions.len() - 1) % actions.len()
                } else {
                    (current + 1) % actions.len()
                };
                self.dialog_focus = Some(actions[next]);
            }
            0x0D | 0x20 => {
                if let Some(id) = self.dialog_focus.filter(|id| Self::dialog_actions(kind).contains(id)) {
                    self.activate(id);
                }
            }
            // Background pages cannot receive navigation keys, wheel or typed
            // text while they are visually covered by the modal.
            _ => {}
        }
        true
    }

    pub(super) fn paint_dialog(&self, paint: &mut widgets::Paint<'_>, w: f32, h: f32) {
        let Some(kind) = self.dialog else {
            return;
        };
        let reveal = self.dialog_reveal(kind);
        if reveal <= 0.01 {
            return;
        }
        let plate = self.dialog_layout(kind).card;
        paint
            .hits
            .push(Hot { id: Self::dialog_plate_id(kind), rect: plate, disabled: false, kind: HotKind::Click });
        let (title, body) = self.dialog_text(kind);
        let (danger, confirm_label, ok_id, extra) = match kind {
            DialogKind::Update => (false, "", ID_UPDATE_OK, None),
            DialogKind::Delete => (true, "删除", ID_DELETE_CONFIRM, None),
            DialogKind::SendQuery(_) => (true, "确认发送", ID_SAVE_FORCE, None),
            DialogKind::ConfirmRead => (false, "一致，保存", ID_SAVE_FORCE, None),
            DialogKind::SaveUnread => {
                (true, "停用保存", ID_SAVE_FORCE, Some(("再次试读", Role::Primary, self.visual(ID_SAVE_RETRY), ID_SAVE_RETRY)))
            }
        };
        let cancel_id = Self::dialog_cancel_id(kind);
        widgets::dialog(
            paint,
            Rect::new(0.0, 0.0, w, h),
            reveal,
            &widgets::Dialog {
                title,
                body: &body,
                confirm: (self.visual(ok_id), self.visual(cancel_id)),
                ids: (ok_id, cancel_id),
                danger,
                extra,
                confirm_label,
                cancel_label: "取消",
            },
        );
    }
}
