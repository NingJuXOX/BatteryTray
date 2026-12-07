//! Windows UI. `--panel`, `--editor` and `--about` open one Direct2D studio.
//! The previous native panels stay available behind `--legacy-*`.

mod about;
mod d2d;
mod debug;
mod editor;
mod panel;
mod shell_ui;
mod studio;
pub(crate) mod task;
pub(crate) mod theme;

use crate::error::Result;
use native_windows_gui as nwg;
use windows::core::PCWSTR;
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
    if has("--legacy-about") {
        about::run()
    } else if has("--legacy-panel") {
        panel::run()
    } else if has("--legacy-editor") {
        editor::run(key)
    } else if has("--debug-ui") {
        debug::run()
    } else if has("--about") {
        studio::run("settings", None)
    } else if has("--editor") {
        studio::run("connect", key)
    } else if has("--panel") {
        studio::run("devices", None)
    } else {
        crate::platform::tray::run()
    }
}

/// Shows a startup error even when GUI initialization failed.
pub fn show_error(title: &str, message: &str) {
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let message: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: both UTF-16 buffers are NUL terminated and remain alive during
    // the modal call; no owner window is needed during startup failure.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(message.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Asks a yes/no question owned by `window`. A missing window handle is not a yes.
pub(crate) fn confirm_yes(window: &nwg::Window, title: &str, message: &str) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONQUESTION, MB_YESNO};

    let Some(raw) = window.handle.hwnd() else {
        return false;
    };
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let message: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: both UTF-16 buffers are NUL terminated and live for the modal call.
    let answer = unsafe {
        MessageBoxW(
            hwnd,
            PCWSTR(message.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_ICONQUESTION,
        )
    };
    answer == IDYES
}

/// A flat on/off control for the native panels.
///
/// A native check box always paints its box white, and the colour cannot be
/// overridden, so a plain push button carries the state instead: the label is
/// encoded into the button text and `theme` draws a small switch plus the label.
pub(crate) struct Toggle {
    pub(crate) button: nwg::Button,
    label: String,
    on: bool,
}

impl Toggle {
    pub(crate) fn build(parent: &nwg::Window, label: &str, on: bool) -> Result<Self> {
        let mut button = nwg::Button::default();
        nwg::Button::builder().parent(parent).build(&mut button)?;
        let mut toggle = Self {
            button,
            label: label.to_owned(),
            on,
        };
        toggle.refresh();
        Ok(toggle)
    }

    pub(crate) fn get(&self) -> bool {
        self.on
    }

    pub(crate) fn set(&mut self, on: bool) {
        self.on = on;
        self.refresh();
    }

    /// Flips the state, repaints, and returns the new value.
    pub(crate) fn flip(&mut self) -> bool {
        self.on = !self.on;
        self.refresh();
        self.on
    }

    fn refresh(&mut self) {
        self.button
            .set_text(&theme::toggle_text(self.on, &self.label));
    }
}

pub(crate) fn status_text(status: crate::protocol::ReadingStatus) -> &'static str {
    use crate::protocol::ReadingStatus as S;
    match status {
        S::Ok => "正常",
        S::Charging => "充电中",
        S::Offline => "离线",
        S::NotFound => "未找到",
        S::Sleeping => "休眠，请唤醒",
        S::Unsupported => "不支持",
        S::Busy => "占用中",
        S::Error => "错误",
        S::Disabled => "已关闭",
        S::Unknown => "等待读取",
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

/// Installs the embedded application icon on a window's title bar and its
/// taskbar button.
///
/// Call this before the window is shown. The Windows 11 taskbar snapshots the
/// icon at first show and does not re-read a later `WM_SETICON`. It also asks
/// for `ICON_SMALL2`, a third slot the title bar never uses, and draws a blank
/// button when that slot and the class icon are both empty. NWG registers its
/// class with a null icon, so both have to be filled here.
pub(crate) fn apply_window_icon(window: &nwg::Window) {
    let Some(raw) = window.handle.hwnd() else {
        return;
    };
    apply_raw_icon(raw as isize);
}

/// Same icon install as [`apply_window_icon`], for a window this crate did not
/// create with native-windows-gui. Call it before the window is shown.
pub(crate) fn apply_raw_icon(raw: isize) {
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageW, SetClassLongPtrW, GCLP_HICON, GCLP_HICONSM, ICON_BIG, ICON_SMALL,
        ICON_SMALL2, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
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

/// Shows a window whose icon was installed by [`apply_window_icon`].
///
/// The window is shown at alpha 0, painted, then revealed. Otherwise Windows
/// presents one frame of the class brush before the theme runs, which is white.
/// The Windows 11 taskbar does not notice an icon that arrives after the
/// button exists, so the button is recreated after the window is opaque.
pub(crate) fn show_window(window: &nwg::Window) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        RedrawWindow, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};

    let Some(raw) = window.handle.hwnd() else {
        window.set_visible(true);
        return;
    };
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    let cloaked = cloak(hwnd);
    window.set_visible(true);
    // SAFETY: hwnd is a live window of this process. The paint runs while the
    // window is still fully transparent, so a white erase is not presented.
    unsafe {
        _ = RedrawWindow(
            hwnd,
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
    }
    if cloaked {
        reveal(hwnd);
    }
    // SAFETY: the taskbar list is a process-local COM object created on the
    // GUI thread, which NWG has already initialized. `DeleteTab` on a window
    // that has no button is a no-op; `AddTab` creates one from the icon stored
    // on the window. The COM pointer is released when it drops.
    unsafe {
        let Ok(taskbar) =
            CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
        else {
            return;
        };
        if taskbar.HrInit().is_err() {
            return;
        }
        match taskbar.DeleteTab(hwnd) {
            Ok(()) => {}
            Err(_) => return,
        }
        let _added = taskbar.AddTab(hwnd);
    }
}

/// Fades a window in over 0.2 seconds. The panel paints its own open motion, so
/// this is for the editor, about, and debug windows, which are still native
/// controls and have no card animation of their own.
pub(crate) fn show_fading(window: &nwg::Window) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::{AnimateWindow, AW_ACTIVATE, AW_BLEND};

    let Some(raw) = window.handle.hwnd() else {
        window.set_visible(true);
        return;
    };
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    // SAFETY: hwnd is a hidden window of this process. The call fades it in and
    // pumps messages for the duration.
    if unsafe { AnimateWindow(hwnd, 200, AW_ACTIVATE | AW_BLEND) }.is_err() {
        window.set_visible(true);
    }
    // SAFETY: same taskbar refresh as show_window. The button is created after
    // the fade so it picks up the window icon.
    unsafe {
        let Ok(taskbar) =
            CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
        else {
            return;
        };
        if taskbar.HrInit().is_err() {
            return;
        }
        if taskbar.DeleteTab(hwnd).is_err() {
            return;
        }
        let _added = taskbar.AddTab(hwnd);
    }
}

/// Makes `hwnd` layered and fully transparent. Returns whether that succeeded.
fn cloak(hwnd: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetLayeredWindowAttributes, SetWindowLongW, GWL_EXSTYLE, LWA_ALPHA,
        WS_EX_LAYERED,
    };

    // SAFETY: hwnd belongs to this process and has not been shown yet.
    unsafe {
        let previous = GetWindowLongW(hwnd, GWL_EXSTYLE);
        SetWindowLongW(hwnd, GWL_EXSTYLE, previous | WS_EX_LAYERED.0 as i32);
        if SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA).is_ok() {
            true
        } else {
            SetWindowLongW(hwnd, GWL_EXSTYLE, previous);
            false
        }
    }
}

/// Shows a window that [`cloak`] hid, and drops the layered style.
///
/// Keeping `WS_EX_LAYERED` would hide the drop shadow. The buffer is already
/// painted, and the class brush is dark, so this reveal is not a white frame.
fn reveal(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetLayeredWindowAttributes, SetWindowLongW, GWL_EXSTYLE, LWA_ALPHA,
        WS_EX_LAYERED,
    };

    // SAFETY: hwnd is the window cloak() just marked layered.
    unsafe {
        if SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA).is_err() {
            let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
            SetWindowLongW(hwnd, GWL_EXSTYLE, style & !(WS_EX_LAYERED.0 as i32));
            return;
        }
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        SetWindowLongW(hwnd, GWL_EXSTYLE, style & !(WS_EX_LAYERED.0 as i32));
    }
}

/// Loads one shared icon frame. The handle is owned by the resource section.
///
/// # Safety
/// `instance` must be this process, and `name` must be a resource id pointer
/// that stays valid for the call.
unsafe fn load_shared_icon(
    instance: windows::Win32::Foundation::HINSTANCE,
    name: PCWSTR,
    size: i32,
) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{
        LoadImageW, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED,
    };

    // SAFETY: caller guarantees the module and resource id. `LR_SHARED` does
    // not allocate a handle this function would have to free.
    let handle = unsafe {
        LoadImageW(
            instance,
            name,
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR | LR_SHARED,
        )
        .ok()?
    };
    if handle.0.is_null() {
        None
    } else {
        Some(handle.0 as isize)
    }
}

/// Loads the embedded application icon at the given pixel size.
///
/// The handle is owned by the resource section (`LR_SHARED`), so callers must
/// not destroy it. Returns `None` when the build has no icon resource or the
/// requested rung is missing.
pub(crate) fn app_icon(size: u32) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        LoadImageW, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED,
    };

    // SAFETY: the module handle names this executable, and `LR_SHARED` returns
    // a borrowed handle that stays valid for the lifetime of the process.
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let handle = LoadImageW(
            HINSTANCE(module.0),
            PCWSTR(APP_ICON_RESOURCE_ID as usize as *const u16),
            IMAGE_ICON,
            size as i32,
            size as i32,
            LR_DEFAULTCOLOR | LR_SHARED,
        )
        .ok()?;
        if handle.0.is_null() {
            return None;
        }
        Some(HICON(handle.0))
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
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    // Applied once before creating any window; a process-wide setting.
    if let Err(error) =
        // SAFETY: SetProcessDpiAwarenessContext only changes process state and
        // is called exactly once here, before any window or DC exists.
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
    {
        crate::diag!("DPI 感知设置失败：{error}");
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
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
                && dpi_x >= 96
            {
                (f64::from(dpi_x) / 96.0).clamp(1.0, 3.0)
            } else {
                1.0
            }
        }
    })
}

/// Scales a logical window size into physical pixels for `Window::builder`.
pub fn window_size(width: i32, height: i32) -> (i32, i32) {
    let scale = ui_scale();
    (
        (f64::from(width) * scale).round() as i32,
        (f64::from(height) * scale).round() as i32,
    )
}

/// Scales a logical size for list-view columns and similar measurements.
pub fn column_width(width: i32) -> i32 {
    (f64::from(width) * ui_scale()).round() as i32
}

/// Places a control using logical coordinates; the macro multiplies every
/// value by the current monitor scale before calling NWG.
#[macro_export]
macro_rules! place {
    ($control:expr, $x:expr, $y:expr, $w:expr, $h:expr) => {{
        let scale = $crate::platform::gui::ui_scale();
        $control.set_position(
            ($x as f64 * scale).round() as i32,
            ($y as f64 * scale).round() as i32,
        );
        $control.set_size(
            ($w as f64 * scale).round() as u32,
            ($h as f64 * scale).round() as u32,
        );
    }};
}

pub(crate) fn init_gui() -> Result<()> {
    enable_dpi_awareness();
    native_windows_gui::init()
        .map_err(|error| crate::error::BatteryTrayError::Gui(error.to_string()))?;
    let mut font = native_windows_gui::Font::default();
    let point_size = (16.0 * ui_scale()).round() as u32;
    match native_windows_gui::Font::builder()
        .family("Microsoft YaHei UI")
        .size_absolute(point_size)
        .build(&mut font)
    {
        Ok(()) => {
            native_windows_gui::Font::set_global_default(Some(font));
        }
        Err(error) => crate::diag!("设置默认字体失败：{error}"),
    }
    Ok(())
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
