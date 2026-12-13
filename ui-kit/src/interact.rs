//! Shared pointer state. Widgets paint a Visual; they do not track hover themselves.

use crate::anim::{AnimationManager, TrackId, CH_FOCUS, CH_HOVER, CH_PRESS, FOCUS, HOVER, PRESS};
use crate::geom::Rect;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Visual {
    pub hover: f32,
    pub press: f32,
    pub focus: f32,
    pub disabled: bool,
}

impl Visual {
    pub const fn rest() -> Self {
        Self {
            hover: 0.0,
            press: 0.0,
            focus: 0.0,
            disabled: false,
        }
    }

    pub const fn hover() -> Self {
        Self {
            hover: 1.0,
            press: 0.0,
            focus: 0.0,
            disabled: false,
        }
    }

    pub const fn pressed() -> Self {
        Self {
            hover: 1.0,
            press: 1.0,
            focus: 0.0,
            disabled: false,
        }
    }

    pub const fn disabled() -> Self {
        Self {
            hover: 0.0,
            press: 0.0,
            focus: 0.0,
            disabled: true,
        }
    }

    pub const fn focused() -> Self {
        Self {
            hover: 0.0,
            press: 0.0,
            focus: 1.0,
            disabled: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotKind {
    Click,
    Slider,
}

#[derive(Clone, Copy, Debug)]
pub struct Hot {
    pub id: u32,
    pub rect: Rect,
    pub disabled: bool,
    pub kind: HotKind,
}

#[derive(Clone, Copy, Debug)]
pub enum Role {
    Subtle,
    Primary,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Add,
    Refresh,
    Close,
    More,
    Gear,
    Mouse,
    Headphone,
    Keyboard,
    Gamepad,
    Custom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusKind {
    Online,
    Charging,
    Sleep,
    Offline,
    Missing,
}

impl StatusKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Online => "在线",
            Self::Charging => "充电",
            Self::Sleep => "休眠",
            Self::Offline => "离线",
            Self::Missing => "未找到",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    Connected,
    Connecting,
    Disconnected,
}

impl LinkState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connected => "已连接",
            Self::Connecting => "正在连接",
            Self::Disconnected => "未连接",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckMark {
    Off,
    On,
    Mixed,
}

/// Top-most enabled hit. Later hits win, so overlays painted last take the pointer.
pub fn hit_at(hits: &[Hot], x: f32, y: f32) -> Option<Hot> {
    hits.iter()
        .rev()
        .find(|hot| !hot.disabled && hot.rect.contains(x, y))
        .copied()
}

pub fn visual_of(anim: &AnimationManager, id: u32, disabled: bool) -> Visual {
    Visual {
        hover: if disabled {
            0.0
        } else {
            anim.get(TrackId::new(id, CH_HOVER))
        },
        press: if disabled {
            0.0
        } else {
            anim.get(TrackId::new(id, CH_PRESS))
        },
        focus: if disabled {
            0.0
        } else {
            anim.get(TrackId::new(id, CH_FOCUS))
        },
        disabled,
    }
}

pub fn sync_visual(
    anim: &mut AnimationManager,
    id: u32,
    hovered: bool,
    pressed: bool,
    focused: bool,
    disabled: bool,
) {
    let hover_goal = if hovered && !disabled { 1.0 } else { 0.0 };
    let press_goal = if pressed && !disabled { 1.0 } else { 0.0 };
    let focus_goal = if focused && !disabled { 1.0 } else { 0.0 };
    anim.set_goal(TrackId::new(id, CH_HOVER), hover_goal, HOVER);
    anim.set_goal(TrackId::new(id, CH_PRESS), press_goal, PRESS);
    anim.set_goal(TrackId::new(id, CH_FOCUS), focus_goal, FOCUS);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_hit_wins_and_disabled_is_skipped() {
        let hits = [
            Hot {
                id: 1,
                rect: Rect::new(0.0, 0.0, 40.0, 40.0),
                disabled: false,
                kind: HotKind::Click,
            },
            Hot {
                id: 2,
                rect: Rect::new(10.0, 10.0, 40.0, 40.0),
                disabled: true,
                kind: HotKind::Click,
            },
            Hot {
                id: 3,
                rect: Rect::new(20.0, 20.0, 10.0, 10.0),
                disabled: false,
                kind: HotKind::Click,
            },
        ];
        assert_eq!(hit_at(&hits, 25.0, 25.0).map(|hot| hot.id), Some(3));
        assert_eq!(hit_at(&hits, 12.0, 12.0).map(|hot| hot.id), Some(1));
        assert!(hit_at(&hits, 80.0, 80.0).is_none());
    }
}
