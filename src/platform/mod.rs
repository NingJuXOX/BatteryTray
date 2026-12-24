//! Windows-specific HID, system integration and native UI.

pub mod gui;
pub mod hid;
pub mod sync;
pub mod system;
pub mod tray;

/// Process creation flag suppressing a transient console window for helper commands.
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Encodes text as a NUL-terminated UTF-16 buffer for Win32 API calls.
pub(crate) fn wide(text: impl AsRef<str>) -> Vec<u16> {
    text.as_ref().encode_utf16().chain(std::iter::once(0)).collect()
}
