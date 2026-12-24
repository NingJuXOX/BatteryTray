//! Windows UI. `--panel`, `--editor` and `--about` open the Direct2D studio.
//!
//! The studio (`studio`, `shell`) is the only interface. It used to sit next to
//! three native-windows-gui windows reachable through `--legacy-*`; those are
//! gone, and with them the GDI theme module and the old Direct2D panel. What is
//! left here is the process-wide setup (DPI, app icon) and the dispatcher.

mod shell;
pub(crate) use shell::tray_style;
mod studio;
pub(crate) mod task;
mod update;

use crate::error::Result;
use crate::platform::wide;
#[cfg(feature = "anim-probe")]
use std::io::Write;
use windows::core::PCWSTR;
#[cfg(feature = "anim-probe")]
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

/// Dispatches the GUI mode selected by command-line arguments.
pub fn run() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = crate::device_api::run_command(&arguments) {
        std::process::exit(code);
    }
    let has = |name: &str| arguments.iter().any(|item| item == name);
    let key = arguments
        .iter()
        .position(|item| item == "--key")
        .and_then(|index| arguments.get(index + 1))
        .cloned();
    if has("--about") {
        studio::run("settings", None)
    } else if has("--editor") {
        studio::run("connect", key)
    } else if has("--panel") {
        studio::run("devices", None)
    } else {
        #[cfg(feature = "anim-probe")]
        if has("--anim-probe") {
            return run_anim_probe();
        }
        crate::platform::tray::run()
    }
}

#[cfg(feature = "anim-probe")]
fn run_anim_probe() -> Result<()> {
    // SAFETY: this binary is a Windows subsystem process. A console is only
    // attached for the probe so the summary is visible; the report file is the record.
    unsafe {
        let _console = windows::Win32::System::Console::AllocConsole();
    }
    match studio::run_probe() {
        Ok(code) => {
            println!("anim-probe exit={code}");
            // Do not lose the exit status while the process tears down graphics and
            // automation state. The report and summary are already flushed and the
            // diagnostic has no pending persistence, so terminate this process directly.
            let status = if let Err(error) = std::io::stdout().flush() {
                eprintln!("anim-probe flush failed: {error}");
                1
            } else {
                code
            };
            // SAFETY: TerminateProcess accepts this process's own pseudo-handle; status is a u32 copy.
            let _already_exited = unsafe { TerminateProcess(GetCurrentProcess(), status as u32) };
            std::process::exit(status);
        }
        Err(error) => {
            eprintln!("anim-probe failed: {error}");
            std::process::exit(2);
        }
    }
}

/// Shows a startup error even when GUI initialization failed.
pub fn show_error(title: &str, message: &str) {
    let title = wide(title);
    let message = wide(message);
    // SAFETY: both UTF-16 buffers are NUL terminated and remain alive during
    // the modal call; no owner window is needed during startup failure.
    unsafe {
        MessageBoxW(None, PCWSTR(message.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONERROR);
    }
}

/// Resource id `build.rs` assigns to `assets/app.ico` when it embeds the icon.
const APP_ICON_RESOURCE_ID: u16 = 1;

/// Frames embedded in `assets/app.ico`. `LoadImageW` with `LR_SHARED` fails
/// unless the requested size is one of these, and a failed big-icon load is
/// exactly what leaves the taskbar button blank while the title bar (small
/// icon) still draws.
const APP_ICON_SIZES: [i32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

/// Picks the embedded frame closest to the DPI-scaled system metric.
fn nearest_icon_size(wanted: i32) -> i32 {
    let mut best = 32;
    let mut best_distance = i32::MAX;
    for size in APP_ICON_SIZES {
        let distance = (size - wanted).abs();
        if distance < best_distance {
            best = size;
            best_distance = distance;
        }
    }
    best
}

/// Installs the embedded application icon on a window this crate created
/// without native-windows-gui. Call it before the window is shown.
///
/// The Windows 11 taskbar snapshots the icon at first show and does not re-read
/// a later `WM_SETICON`. It also asks for `ICON_SMALL2`, a third slot the title
/// bar never uses, and draws a blank button when that slot and the class icon
/// are both empty, so both have to be filled here.
pub(crate) fn apply_raw_icon(raw: isize) {
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageW, SetClassLongPtrW, GCLP_HICON, GCLP_HICONSM, ICON_BIG, ICON_SMALL, ICON_SMALL2, SM_CXICON, SM_CXSMICON,
        SM_CYICON, SM_CYSMICON, WM_SETICON,
    };

    let hwnd = HWND(raw as *mut core::ffi::c_void);
    // SAFETY: `LR_SHARED` handles belong to the resource section and are never
    // destroyed here. `WM_SETICON` and `SetClassLongPtrW` only store them.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let instance = HINSTANCE(module.0);
        let name = PCWSTR(APP_ICON_RESOURCE_ID as usize as *const u16);
        let dpi = GetDpiForWindow(hwnd);
        let mut small = load_shared_icon(
            instance,
            name,
            nearest_icon_size(
                GetSystemMetricsForDpi(SM_CXSMICON, dpi)
                    .max(GetSystemMetricsForDpi(SM_CYSMICON, dpi))
                    .max(16),
            ),
        );
        let big = load_shared_icon(
            instance,
            name,
            nearest_icon_size(
                GetSystemMetricsForDpi(SM_CXICON, dpi)
                    .max(GetSystemMetricsForDpi(SM_CYICON, dpi))
                    .max(16),
            ),
        );
        if small.is_none() {
            small = big;
        }
        let Some(small) = small else {
            return;
        };
        let big = big.unwrap_or(small);
        for slot in [ICON_SMALL, ICON_SMALL2] {
            SendMessageW(hwnd, WM_SETICON, WPARAM(slot as usize), LPARAM(small));
        }
        SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(big));
        SetClassLongPtrW(hwnd, GCLP_HICONSM, small);
        SetClassLongPtrW(hwnd, GCLP_HICON, big);
    }
}

/// Loads one shared icon frame. The handle is owned by the resource section.
///
/// # Safety
/// `instance` must be this process, and `name` must be a resource id pointer
/// that stays valid for the call.
unsafe fn load_shared_icon(instance: windows::Win32::Foundation::HINSTANCE, name: PCWSTR, size: i32) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{LoadImageW, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED};

    // SAFETY: caller guarantees the module and resource id. `LR_SHARED` does
    // not allocate a handle this function would have to free.
    let handle = unsafe { LoadImageW(instance, name, IMAGE_ICON, size, size, LR_DEFAULTCOLOR | LR_SHARED).ok()? };
    if handle.0.is_null() {
        None
    } else {
        Some(handle.0 as isize)
    }
}

static DPI_SCALE: std::sync::OnceLock<f64> = std::sync::OnceLock::new();

/// Enables Per-Monitor V2 DPI awareness once, before any window is created.
///
/// Windows then renders our text/borders at native resolution instead of
/// stretching the whole window as a bitmap, which is what made the UI look
/// blurry at 125%. `ui_scale()` tells our layout code how much to enlarge
/// every logical coordinate so the window keeps the same physical size.
pub fn enable_dpi_awareness() {
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    // Applied once before creating any window; a process-wide setting.
    if let Err(error) =
        // SAFETY: SetProcessDpiAwarenessContext only changes process state and
        // is called exactly once here, before any window or DC exists.
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
    {
        crate::diag_err!("DPI 感知设置失败：{error}");
    }
}

/// Effective scale factor of the primary monitor (1.0 at 100%, 1.25 at 125%).
///
/// `GetDpiForSystem()` cannot be used here: on machines where the scaling is
/// configured per monitor it still reports 96. `GetDpiForMonitor` returns the
/// real effective DPI regardless of the process's awareness mode.
pub fn ui_scale() -> f64 {
    *DPI_SCALE.get_or_init(|| {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
        use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        // SAFETY: both APIs only read monitor state; pointers are valid locals.
        unsafe {
            let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut dpi_x = 0_u32;
            let mut dpi_y = 0_u32;
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() && dpi_x >= 96 {
                (f64::from(dpi_x) / 96.0).clamp(1.0, 3.0)
            } else {
                1.0
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::nearest_icon_size;

    #[test]
    fn nearest_icon_size_stays_on_an_embedded_frame() {
        assert_eq!(nearest_icon_size(32), 32);
        assert_eq!(nearest_icon_size(16), 16);
        // 175% scaling asks for 56, which is not in the icon file.
        assert_eq!(nearest_icon_size(56), 48);
        assert_eq!(nearest_icon_size(1), 16);
        assert_eq!(nearest_icon_size(200), 256);
    }
}
