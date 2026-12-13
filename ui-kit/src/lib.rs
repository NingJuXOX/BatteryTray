//! Fluent component kit for BatteryTray.
//!
//! The tray itself is not linked to this crate. Tokens and motion timings are
//! ported from the studio window so a later integration can swap the private
//! shell_ui palette for these types without changing the look.
//!
//! Run the gallery with: cargo run --manifest-path ui-kit/Cargo.toml

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod anim;
pub mod frame;
pub mod gallery;
pub mod geom;
pub mod glyph;
pub mod hitch;
pub mod host;
pub mod interact;
pub mod paint;
pub mod theme;
mod tray_icon;
pub mod widgets;

pub use anim::AnimationManager;
pub use host::{run, show_error};
pub use theme::{Theme, ThemeMode, ACCENTS};
