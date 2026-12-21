//! BatteryTray core library.
//!
//! Portable protocol, configuration and refresh-policy code is separated from
//! the Windows implementation so behavior can be tested without real hardware.

pub mod battery;
pub mod config;
pub mod descriptor;
pub mod diagnostics;
pub mod error;
pub mod icon;
pub mod log;
pub mod policy;
pub mod profiles;
pub mod protocol;
mod protocols;
pub mod refresh;
pub mod snapshot;

#[cfg(test)]
mod test_support;

#[cfg(windows)]
pub mod analysis;
#[cfg(windows)]
pub mod candidates;
#[cfg(windows)]
pub mod device_api;
#[cfg(windows)]
pub mod platform;

pub use error::{BatteryTrayError, Result};
