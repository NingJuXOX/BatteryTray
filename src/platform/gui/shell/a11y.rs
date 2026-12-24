//! Host-owned UI Automation tree assembly and action routing for rail, modal
//! dialogs, and transient toast announcements.

use super::{
    DialogKind, Shell, CH_REVEAL, ID_DELETE_CONFIRM, ID_SAVE_FORCE, ID_SAVE_RETRY, ID_UPDATE_OK, NAV_CONNECT, NAV_DEVICES,
    NAV_SETTINGS, TOAST_ID,
};
use ningora::anim::TrackId;
use ningora::geom::Rect;
use ningora::ui::{AccessibilityAction, AccessibilityNode, AccessibilityRole, NodeId};
use ningora::widgets;

// Host-owned semantic IDs live outside the hashed IDs produced by the
// declarative runtime for page nodes. Keys below are their stable UIA IDs.
pub(super) const A11Y_NAV_BASE: u64 = 0xFFFF_0000_0000_0001;
pub(super) const A11Y_NAV: [(u32, &str, &str, &str); 3] = [
    (NAV_DEVICES, "nav-devices", "devices", "切换到设备页"),
    (NAV_CONNECT, "nav-connect", "connect", "切换到接入页"),
    (NAV_SETTINGS, "nav-settings", "settings", "切换到设置页"),
];
// Stable host-owned modal nodes. Only the dialog subtree is published while
// modal; its action IDs still route through Shell::activate.
pub(super) const A11Y_DIALOG_ROOT: u64 = 0xFFFF_0000_0000_0100;
pub(super) const A11Y_DIALOG_CONFIRM: u64 = A11Y_DIALOG_ROOT + 1;
pub(super) const A11Y_DIALOG_CANCEL: u64 = A11Y_DIALOG_ROOT + 2;
pub(super) const A11Y_DIALOG_EXTRA: u64 = A11Y_DIALOG_ROOT + 3;
/// Host-painted transient toast, published only while it is visibly shown.
pub(super) const A11Y_STATUS: u64 = 0xFFFF_0000_0000_0200;

impl Shell {
    pub(super) fn refresh_accessibility(&mut self) {
        if let Some(kind) = self.dialog {
            // The painted dialog is host-owned (legacy widgets). Publish only
            // its subtree: background page and rail controls must not remain
            // actionable through assistive technology while the modal is open.
            let layout = self.dialog_layout(kind);
            let (title, body) = self.dialog_text(kind);
            let root = NodeId::from_raw(A11Y_DIALOG_ROOT);
            let root_key = match kind {
                DialogKind::Update => "dialog-update",
                DialogKind::SaveUnread => "dialog-save-unread",
                DialogKind::SendQuery(_) => "dialog-query",
                DialogKind::ConfirmRead => "dialog-confirm-read",
                DialogKind::Delete => "dialog-delete",
            };
            let mut nodes = vec![AccessibilityNode {
                id: root,
                parent: None,
                key: Some(root_key.to_owned()),
                role: AccessibilityRole::Dialog,
                name: title.to_owned(),
                description: Some(body),
                value: None,
                numeric_value: None,
                checked: None,
                selected: None,
                enabled: true,
                focused: false,
                bounds: layout.card,
                visible: true,
            }];
            let mut button = |node: u64, key: &str, action_id: u32, label: &str, bounds: Rect| {
                nodes.push(AccessibilityNode {
                    id: NodeId::from_raw(node),
                    parent: Some(root),
                    key: Some(key.to_owned()),
                    role: AccessibilityRole::Button,
                    name: label.to_owned(),
                    description: None,
                    value: None,
                    numeric_value: None,
                    checked: None,
                    selected: None,
                    enabled: true,
                    focused: self.dialog_focus == Some(action_id),
                    bounds,
                    visible: true,
                });
            };
            button(A11Y_DIALOG_CANCEL, "dialog-cancel", Self::dialog_cancel_id(kind), "取消", layout.cancel);
            if let Some(extra) = layout.extra {
                button(A11Y_DIALOG_EXTRA, "dialog-retry", ID_SAVE_RETRY, "再次试读", extra);
            }
            let (confirm_action, confirm_label) = match kind {
                DialogKind::SaveUnread => (ID_SAVE_FORCE, "停用保存"),
                DialogKind::SendQuery(_) => (ID_SAVE_FORCE, "确认发送"),
                DialogKind::ConfirmRead => (ID_SAVE_FORCE, "一致，保存"),
                DialogKind::Update => (ID_UPDATE_OK, "确定"),
                DialogKind::Delete => (ID_DELETE_CONFIRM, "删除"),
            };
            button(A11Y_DIALOG_CONFIRM, "dialog-confirm", confirm_action, confirm_label, layout.confirm);
            self.accessibility_nodes = nodes;
            return;
        }
        let page_nodes = self.page_ui().accessibility();
        let mut nodes = Vec::with_capacity(page_nodes.len() + A11Y_NAV.len());
        nodes.extend_from_slice(page_nodes);
        let nav = Self::rail_rect();
        let page = self.session.page();
        for (index, (id, key, target, description)) in A11Y_NAV.iter().enumerate() {
            nodes.push(AccessibilityNode {
                id: NodeId::from_raw(A11Y_NAV_BASE + index as u64),
                parent: None,
                key: Some((*key).to_owned()),
                role: AccessibilityRole::Tab,
                name: ["设备", "接入", "设置"][index].to_owned(),
                description: Some((*description).to_owned()),
                value: None,
                numeric_value: None,
                checked: None,
                selected: Some(page == *target),
                enabled: true,
                focused: self.nav_focus == Some(*id),
                bounds: widgets::nav_slot(nav, A11Y_NAV.len(), index),
                visible: true,
            });
        }
        // Toast bubbles are painted by legacy widgets, not by a declarative
        // page. Publish the same text and geometry as a non-interactive polite
        // status only while it is visible; the modal branch above deliberately
        // excludes it, so a covered background message cannot leak into the tree.
        if self.anim.get(TrackId::new(TOAST_ID, CH_REVEAL)) > 0.01 && !self.toast.is_empty() {
            nodes.push(AccessibilityNode {
                id: NodeId::from_raw(A11Y_STATUS),
                parent: None,
                key: Some("status-toast".to_owned()),
                role: AccessibilityRole::Status,
                name: self.toast.clone(),
                description: None,
                value: None,
                numeric_value: None,
                checked: None,
                selected: None,
                enabled: true,
                focused: false,
                bounds: Rect::new(self.last_rect.w - 360.0, self.last_rect.h - 64.0, 320.0, 40.0),
                visible: true,
            });
        }
        self.accessibility_nodes = nodes;
    }

    pub(super) fn handle_accessibility_action(&mut self, node: u64, action: &AccessibilityAction) -> bool {
        if self.dialog.is_some() {
            let Some(action_id) = self.dialog_action_for_node(node) else {
                // Unknown/stale targets, the dialog root, and every background
                // page or rail node are rejected while the modal is open.
                return false;
            };
            match action {
                AccessibilityAction::Click => {
                    self.dialog_focus = Some(action_id);
                    self.activate(action_id);
                }
                AccessibilityAction::Focus => self.dialog_focus = Some(action_id),
                _ => return false,
            }
            return true;
        }
        // A queued request for a dialog control must not fall through to a
        // same-numbered runtime node after the dialog has closed.
        if (A11Y_DIALOG_ROOT..=A11Y_DIALOG_EXTRA).contains(&node) {
            return false;
        }
        if node == A11Y_STATUS {
            return false;
        }
        if let Some(id) = Self::rail_for_node(node) {
            match action {
                AccessibilityAction::Click => {
                    self.nav_focus = Some(id);
                    self.activate(id);
                }
                AccessibilityAction::Focus => self.nav_focus = Some(id),
                _ => return false,
            }
            return true;
        }
        // Moving AT focus into the page clears the rail's visible focus.
        self.nav_focus = None;
        let handled = self.page_ui_mut().accessibility_action(node, action.clone());
        if handled {
            self.apply_page_messages();
        }
        handled
    }

    fn rail_for_node(node: u64) -> Option<u32> {
        let offset = node.checked_sub(A11Y_NAV_BASE)?;
        usize::try_from(offset)
            .ok()
            .and_then(|index| A11Y_NAV.get(index))
            .map(|item| item.0)
    }
}
