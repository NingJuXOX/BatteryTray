//! Gallery window. DIP layout, real DPI, and the same high-resolution frame clock as the studio.
//!
//! The studio forces dpi to 96 and sizes the window with ui_scale. This page does the
//! opposite on purpose: the user can switch 100/125/150/175/200 and follow the monitor,
//! and Direct2D is told the real DPI so text and strokes stay sharp.

use crate::gallery::Gallery;
use crate::geom::{physical, to_dip};
use crate::paint::{self, Fonts};
use crate::theme::system_light;
use std::cell::RefCell;
use std::time::Instant;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    BOOL, HANDLE, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, D2D1_FACTORY_OPTIONS,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetDC, GetDeviceCaps, InvalidateRect, MonitorFromWindow, ReleaseDC,
    MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT, VREFRESH,
};
use windows::Win32::System::Console::AllocConsole;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
    TIMER_ALL_ACCESS,
};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW,
    GetSystemMetrics, KillTimer, LoadCursorW, MessageBoxW, MsgWaitForMultipleObjectsEx,
    PeekMessageW, PostQuitMessage, RegisterClassW, SetCursor, SetTimer, SetWindowPos, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, HMENU, IDC_ARROW, IDC_HAND, MB_ICONERROR, MB_OK, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_SHOW, WINDOW_EX_STYLE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_QUIT, WM_SETCURSOR,
    WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

const IDLE_TIMER: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_CHAR: u32 = 0x0102;
const WM_IME_CHAR: u32 = 0x0286;
const CLASS_NAME: &str = "BatteryTrayUiGallery";
const DESIGN_W: f32 = 1120.0;
const DESIGN_H: f32 = 760.0;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static PACER: RefCell<Option<FramePacer>> = const { RefCell::new(None) };
    /// Raw timer handle for the pump. 0 means the high-resolution clock is gone.
    static BEAT: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static WINDOW: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

struct App {
    gallery: Gallery,
    factory: ID2D1Factory,
    fonts: Fonts,
    target: Option<ID2D1HwndRenderTarget>,
    render_dpi: u32,
    last_tick: Instant,
    tracking: bool,
    dark_frame: bool,
}

struct FramePacer {
    timer: HANDLE,
    armed: std::cell::Cell<bool>,
}

impl Drop for FramePacer {
    fn drop(&mut self) {
        // SAFETY: the timer was created by this process and is not waited on elsewhere.
        let _closed = unsafe { windows::Win32::Foundation::CloseHandle(self.timer) };
    }
}

impl FramePacer {
    fn open() -> windows::core::Result<Self> {
        // SAFETY: no name, so the timer is private to this process.
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )?
        };
        Ok(Self {
            timer,
            armed: std::cell::Cell::new(false),
        })
    }

    fn arm(&self, micros: i64) {
        let due = -micros.max(1_000) * 10;
        // SAFETY: the timer handle is ours. A relative due time is a negative 100ns count.
        let armed = unsafe { SetWaitableTimer(self.timer, &due, 0, None, None, false) };
        if armed.is_ok() {
            self.armed.set(true);
        }
    }

    fn disarm(&self) {
        if !self.armed.get() {
            return;
        }
        self.armed.set(false);
        // SAFETY: a null due time cancels the pending beat. Leaving it signaled
        // would make the pump return immediately and spin.
        let cancelled =
            unsafe { SetWaitableTimer(self.timer, std::ptr::null(), 0, None, None, false) };
        if cancelled.is_err() {
            self.arm(600_000_000);
        }
    }
}

pub fn run() -> Result<(), String> {
    enable_dpi();
    let system_dpi = primary_dpi();
    let mut gallery = Gallery::new(system_light(), system_dpi);
    let hwnd = create_window(gallery.desired_dpi())?;
    let (factory, fonts) = create_draw()?;
    let pacer = FramePacer::open().map_err(|error| error.to_string())?;
    BEAT.with(|slot| slot.set(pacer.timer.0 as isize));
    WINDOW.with(|slot| slot.set(hwnd.0 as isize));
    pacer.arm(frame_micros());
    PACER.with(|slot| *slot.borrow_mut() = Some(pacer));
    let render_dpi = window_dpi(hwnd);
    gallery.set_system_dpi(render_dpi);
    APP.with(|slot| {
        *slot.borrow_mut() = Some(App {
            gallery,
            factory,
            fonts,
            target: None,
            render_dpi,
            last_tick: Instant::now(),
            tracking: false,
            dark_frame: false,
        });
    });
    // SAFETY: the window was just created on this thread.
    let shown = unsafe { ShowWindow(hwnd, SW_SHOW) };
    let _visible = shown.as_bool();
    apply_dpi(hwnd, render_dpi, None);
    apply_frame(hwnd, !system_light());
    if std::env::args().any(|arg| arg == "--bench") {
        return bench(hwnd);
    }
    pump()
}

pub fn show_error(message: &str) {
    let text = wide(message);
    let title = wide("BatteryTray 组件库");
    // SAFETY: both strings are NUL-terminated locals. No owner window yet.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        )
    };
}

fn enable_dpi() {
    // SAFETY: process-wide, must run before any window. Failure means awareness is already set.
    let _aware =
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

fn primary_dpi() -> u32 {
    // SAFETY: the primary monitor handle is valid for this call. Outputs are locals.
    unsafe {
        let monitor = MonitorFromWindow(HWND::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut x = 0u32;
        let mut y = 0u32;
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_ok() && x >= 96 {
            return x;
        }
    }
    96
}

fn window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: hwnd is the gallery window, already created.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi >= 96 {
        dpi
    } else {
        96
    }
}

fn create_draw() -> Result<(ID2D1Factory, Fonts), String> {
    let options = D2D1_FACTORY_OPTIONS::default();
    // SAFETY: options is a local. The factory is single-threaded, matching the window proc.
    let factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, Some(&options)) }
            .map_err(|error| error.to_string())?;
    // SAFETY: no extra options. The factory outlives every text format.
    let write: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
        .map_err(|error| error.to_string())?;
    let fonts = Fonts::open(&write).map_err(|error| error.to_string())?;
    Ok((factory, fonts))
}

fn create_window(dpi: u32) -> Result<HWND, String> {
    let class = wide(CLASS_NAME);
    let title = wide("BatteryTray 组件库");
    // SAFETY: the module handle is the current exe. The class name outlives registration.
    let instance = unsafe { GetModuleHandleW(None) }.map_err(|error| error.to_string())?;
    // SAFETY: loads a system-defined cursor; the handle stays owned by the system and is only passed on to SetCursor.
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.map_err(|error| error.to_string())?;
    let window_class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        hCursor: cursor,
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    // SAFETY: the class is not registered yet in this process. A zero atom means failure.
    let atom = unsafe { RegisterClassW(&window_class) };
    if atom == 0 {
        return Err("注册窗口类失败".to_owned());
    }
    let (width, height) = outer_size(DESIGN_W, DESIGN_H, dpi);
    let (x, y) = center(width, height);
    // SAFETY: the class name and title are NUL-terminated and outlive the call.
    // SAFETY: the class name and title are NUL-terminated and outlive the call.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            width,
            height,
            None,
            HMENU::default(),
            instance,
            None,
        )
    }
    .map_err(|error| error.to_string())?;
    // SAFETY: a null rect invalidates the whole client area. The idle timer belongs to this window.
    let _marked = unsafe { InvalidateRect(hwnd, None, false) };
    // SAFETY: associates a timer with a window handle owned by this frame; the timer dies with the window.
    let _timer = unsafe { SetTimer(hwnd, IDLE_TIMER, 400, None) };
    Ok(hwnd)
}

fn pump() -> Result<(), String> {
    let mut message = MSG::default();
    loop {
        let beat = BEAT.with(std::cell::Cell::get);
        if beat != 0 {
            let handles = [HANDLE(beat as *mut core::ffi::c_void)];
            // SAFETY: the slice is the live waitable timer owned by PACER.
            // GetMessageW never wakes for that timer, so a 0.16s ease used to
            // advance only on the 400ms idle timer.
            let status = unsafe {
                MsgWaitForMultipleObjectsEx(
                    Some(&handles),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            if status == WAIT_OBJECT_0 {
                let raw = WINDOW.with(std::cell::Cell::get);
                if raw != 0 {
                    tick(HWND(raw as *mut core::ffi::c_void));
                }
            }
            loop {
                // SAFETY: message is a local. PM_REMOVE hands the message to us.
                let found = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) };
                if !found.as_bool() {
                    break;
                }
                if message.message == WM_QUIT {
                    BEAT.with(|slot| slot.set(0));
                    return Ok(());
                }
                // SAFETY: message was filled by PeekMessageW above.
                unsafe {
                    let _translated = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            continue;
        }
        // SAFETY: message is a local. A zero return is WM_QUIT, negative is an error.
        let status = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if status.0 == 0 {
            return Ok(());
        }
        if status.0 < 0 {
            return Err("消息循环中断".to_owned());
        }
        // SAFETY: message was just filled by GetMessageW.
        unsafe {
            let _translated = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn outer_size(dip_w: f32, dip_h: f32, dpi: u32) -> (i32, i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: physical(dip_w, dpi),
        bottom: physical(dip_h, dpi),
    };
    // SAFETY: rect is a local. The style matches the window we create.
    let _adjusted = unsafe {
        AdjustWindowRectExForDpi(
            &mut rect,
            WS_OVERLAPPEDWINDOW,
            false,
            WINDOW_EX_STYLE::default(),
            dpi,
        )
    };
    let mut width = rect.right - rect.left;
    let mut height = rect.bottom - rect.top;
    // SAFETY: reads a global screen metric; the call takes no pointers.
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    // SAFETY: reads a global screen metric; the call takes no pointers.
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    width = width.min(screen_w - 48).max(640);
    height = height.min(screen_h - 64).max(480);
    (width, height)
}

fn center(width: i32, height: i32) -> (i32, i32) {
    // SAFETY: reads a global screen metric; the call takes no pointers.
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    // SAFETY: reads a global screen metric; the call takes no pointers.
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    ((screen_w - width) / 2, (screen_h - height) / 2)
}

fn apply_dpi(hwnd: HWND, dpi: u32, origin: Option<RECT>) {
    let (width, height) = outer_size(DESIGN_W, DESIGN_H, dpi);
    let (x, y) = if let Some(rect) = origin {
        (rect.left, rect.top)
    } else {
        center(width, height)
    };
    // SAFETY: hwnd is the gallery window. SWP_NOZORDER keeps the z-order.
    let _moved = unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn frame_micros() -> i64 {
    let hz = display_hz().clamp(30, 240);
    let divisor = (hz / 72).max(1);
    1_000_000 / i64::from(hz / divisor).max(30)
}

fn display_hz() -> u32 {
    // SAFETY: the device context is the screen. 60 is the fallback the studio uses.
    unsafe {
        let dc = GetDC(None);
        let hz = GetDeviceCaps(dc, VREFRESH);
        let _released = ReleaseDC(None, dc);
        if hz > 0 {
            hz as u32
        } else {
            60
        }
    }
}

fn client_px(hwnd: HWND) -> (u32, u32) {
    let mut rect = RECT::default();
    // SAFETY: rect is a local. A failure leaves zeros, which the caller skips.
    let _read = unsafe { GetClientRect(hwnd, &mut rect) };
    let w = (rect.right - rect.left).max(0) as u32;
    let h = (rect.bottom - rect.top).max(0) as u32;
    (w, h)
}

fn pointer(lparam: LPARAM, dpi: u32) -> (f32, f32) {
    let x = (lparam.0 & 0xffff) as u16 as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
    (to_dip(x, dpi), to_dip(y, dpi))
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        // SAFETY: the idle timer belongs to this window.
        let _stopped = unsafe { KillTimer(hwnd, IDLE_TIMER) };
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.target = None;
                paint::drop_brushes();
            }
        });
        BEAT.with(|slot| slot.set(0));
        PACER.with(|slot| {
            slot.borrow_mut().take();
        });
        // SAFETY: PostQuitMessage takes no pointers.
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_TIMER {
        tick(hwnd);
        return LRESULT(0);
    }
    if msg == WM_PAINT {
        paint_window(hwnd);
        // A visible pulse or a track that started during paint still needs the next beat.
        // Invalidating here would recurse through WM_PAINT; arming the clock is enough.
        let again = APP.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|app| app.gallery.wants_frames())
        });
        if again {
            PACER.with(|slot| {
                if let Some(pacer) = slot.borrow().as_ref() {
                    pacer.arm(frame_micros());
                }
            });
        }
        return LRESULT(0);
    }
    if msg == WM_SIZE {
        resize_target(hwnd);
        invalidate(hwnd);
        return LRESULT(0);
    }
    if msg == WM_DPICHANGED {
        on_dpi(hwnd, wparam, lparam);
        return LRESULT(0);
    }
    if msg == WM_SETTINGCHANGE {
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.gallery.set_system_light(system_light());
            }
        });
        invalidate(hwnd);
        return LRESULT(0);
    }
    if msg == WM_SETCURSOR {
        let hand = APP.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|app| app.gallery.hand_cursor())
        });
        if hand {
            // SAFETY: IDC_HAND is a shared system cursor.
            if let Ok(cursor) = unsafe { LoadCursorW(None, IDC_HAND) } {
                // SAFETY: installs a cursor handle owned by the system for the current thread.
                unsafe { SetCursor(cursor) };
                return LRESULT(1);
            }
        }
        // SAFETY: forwards the untouched message parameters to the default window procedure.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_MOUSEMOVE
        || msg == WM_LBUTTONDOWN
        || msg == WM_LBUTTONUP
        || msg == WM_MOUSEWHEEL
        || msg == WM_MOUSELEAVE
        || msg == WM_KEYDOWN
        || msg == WM_CHAR
        || msg == WM_IME_CHAR
    {
        handle_input(hwnd, msg, wparam, lparam);
        return LRESULT(0);
    }
    // SAFETY: forwards the untouched message parameters to the default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn handle_input(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) {
    if msg == WM_MOUSEWHEEL {
        let delta = ((wparam.0 >> 16) as u16 as i16) as i32;
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.gallery.wheel(delta);
            }
        });
        invalidate(hwnd);
        return;
    }
    if msg == WM_MOUSELEAVE {
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.tracking = false;
                app.gallery.pointer_leave();
            }
        });
        invalidate(hwnd);
        return;
    }
    if msg == WM_KEYDOWN {
        let vk = wparam.0 as u16;
        // SAFETY: 0x10 is VK_SHIFT. Negative means the key is down.
        let shift = unsafe { GetKeyState(0x10) } < 0;
        let handled = APP.with(|slot| {
            slot.borrow_mut()
                .as_mut()
                .is_some_and(|app| app.gallery.key(vk, shift))
        });
        if handled {
            sync_dpi(hwnd);
            invalidate(hwnd);
        }
        return;
    }
    if msg == WM_CHAR || msg == WM_IME_CHAR {
        let Some(ch) = char::from_u32(wparam.0 as u32) else {
            return;
        };
        let handled = APP.with(|slot| {
            slot.borrow_mut()
                .as_mut()
                .is_some_and(|app| app.gallery.insert_char(ch))
        });
        if handled {
            invalidate(hwnd);
        }
        return;
    }
    let dpi = APP.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|app| app.render_dpi)
            .unwrap_or(96)
    });
    let (x, y) = pointer(lparam, dpi);
    if msg == WM_MOUSEMOVE {
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                if !app.tracking {
                    let mut event = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    // SAFETY: event is a local describing this window. Failure just skips leave messages.
                    let _tracked = unsafe { TrackMouseEvent(&mut event) };
                    app.tracking = true;
                }
                if app.gallery.pointer_move(x, y) {
                    invalidate(hwnd);
                }
            }
        });
        return;
    }
    if msg == WM_LBUTTONDOWN {
        // SAFETY: capture is released on button up. The window is ours.
        unsafe { SetCapture(hwnd) };
        // Swallowing this message skips the default focus change, so Esc would never arrive.
        // SAFETY: moves keyboard focus to a window this process owns.
        let _focused = unsafe { SetFocus(hwnd) };
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.gallery.pointer_down(x, y);
            }
        });
        invalidate(hwnd);
        return;
    }
    if msg == WM_LBUTTONUP {
        // SAFETY: balances SetCapture. Extra release is harmless.
        let _released = unsafe { ReleaseCapture() };
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.gallery.pointer_up(x, y);
            }
        });
        sync_dpi(hwnd);
        invalidate(hwnd);
    }
}

fn sync_dpi(hwnd: HWND) {
    let next = APP.with(|slot| {
        slot.borrow().as_ref().and_then(|app| {
            let desired = app.gallery.desired_dpi();
            if desired != app.render_dpi {
                Some(desired)
            } else {
                None
            }
        })
    });
    if let Some(dpi) = next {
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.render_dpi = dpi;
                if let Some(target) = &app.target {
                    // SAFETY: dpi is the preview the user just picked, in DPI units.
                    unsafe { target.SetDpi(dpi as f32, dpi as f32) };
                }
            }
        });
        apply_dpi(hwnd, dpi, None);
    }
}

fn on_dpi(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
    let dpi = (wparam.0 & 0xffff) as u32;
    let suggested = if lparam.0 != 0 {
        // SAFETY: WM_DPICHANGED passes a pointer to a suggested RECT, valid for this call.
        Some(unsafe { *(lparam.0 as *const RECT) })
    } else {
        None
    };
    let follow = APP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(app) = guard.as_mut() else {
            return false;
        };
        app.gallery.set_system_dpi(dpi.max(96));
        let follow = matches!(app.gallery.dpi_choice, crate::gallery::DpiChoice::Follow);
        if follow {
            app.render_dpi = dpi.max(96);
            if let Some(target) = &app.target {
                // SAFETY: the system just reported this DPI for the window.
                unsafe { target.SetDpi(app.render_dpi as f32, app.render_dpi as f32) };
            }
        }
        follow
    });
    if follow {
        if let Some(rect) = suggested {
            // SAFETY: the suggested rect keeps the window on the monitor Windows picked.
            let _moved = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }
    }
    invalidate(hwnd);
}

fn tick(hwnd: HWND) {
    let now = Instant::now();
    let still = APP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(app) = guard.as_mut() else {
            return false;
        };
        let dt = now
            .saturating_duration_since(app.last_tick)
            .as_secs_f32()
            .clamp(0.008, 0.05);
        app.last_tick = now;
        app.gallery.frame(now, dt)
    });
    if still {
        invalidate(hwnd);
    } else {
        PACER.with(|slot| {
            if let Some(pacer) = slot.borrow().as_ref() {
                pacer.disarm();
            }
        });
    }
}

fn invalidate(hwnd: HWND) {
    // SAFETY: a null rect invalidates the whole client area.
    let _marked = unsafe { InvalidateRect(hwnd, None, false) };
    PACER.with(|slot| {
        if let Some(pacer) = slot.borrow().as_ref() {
            pacer.arm(frame_micros());
        }
    });
}

fn resize_target(hwnd: HWND) {
    let (w, h) = client_px(hwnd);
    if w == 0 || h == 0 {
        return;
    }
    APP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(app) = guard.as_mut() else {
            return;
        };
        if let Some(target) = app.target.clone() {
            let size = D2D_SIZE_U {
                width: w,
                height: h,
            };
            // SAFETY: size is the current client area of this target's window.
            if unsafe { target.Resize(&size) }.is_ok() {
                // SAFETY: sets the dpi of the render target owned by this app.
                unsafe { target.SetDpi(app.render_dpi as f32, app.render_dpi as f32) };
                return;
            }
            app.target = None;
            paint::drop_brushes();
        }
    });
}

fn paint_window(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: BeginPaint and EndPaint are paired on this HWND.
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    APP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(app) = guard.as_mut() else {
            return;
        };
        if ensure_target(app, hwnd).is_err() {
            return;
        }
        let Some(target) = app.target.clone() else {
            return;
        };
        let (px_w, px_h) = client_px(hwnd);
        let width = to_dip(px_w as i32, app.render_dpi);
        let height = to_dip(px_h as i32, app.render_dpi);
        // SAFETY: BeginDraw and EndDraw are paired. The target belongs to this window.
        unsafe { target.BeginDraw() };
        app.gallery.paint(&target, &app.fonts, width, height);
        // SAFETY: balances BeginDraw. A failure means the device was lost; drop the target.
        if unsafe { target.EndDraw(None, None) }.is_err() {
            app.target = None;
            paint::drop_brushes();
        }
        // Immersive dark mode is a synchronous DWM call. Applying it while the
        // light track is still moving stalls the fade once, at the 0.5 crossing.
        let light = crate::anim::TrackId::new(crate::anim::THEME_ID, crate::anim::CH_LIGHT);
        let moving = (app.gallery.anim.get(light) - app.gallery.anim.goal(light)).abs() > 0.02;
        if !moving {
            let dark = app.gallery.theme.palette(&app.gallery.anim).dark;
            if dark != app.dark_frame {
                app.dark_frame = dark;
                apply_frame(hwnd, dark);
            }
        }
    });
    if !hdc.is_invalid() {
        // SAFETY: ps was filled by BeginPaint for this exact WM_PAINT.
        let _ended = unsafe { EndPaint(hwnd, &ps) };
    }
}

fn ensure_target(app: &mut App, hwnd: HWND) -> Result<(), String> {
    let (w, h) = client_px(hwnd);
    if w == 0 || h == 0 {
        return Err("窗口尚未显示".to_owned());
    }
    if app.target.is_some() {
        return Ok(());
    }
    let dpi = app.render_dpi as f32;
    let render = D2D1_RENDER_TARGET_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: dpi,
        dpiY: dpi,
        ..Default::default()
    };
    let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd,
        pixelSize: D2D_SIZE_U {
            width: w,
            height: h,
        },
        presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
    };
    // SAFETY: hwnd is the gallery window. Both property structs outlive the call.
    let target = unsafe { app.factory.CreateHwndRenderTarget(&render, &hwnd_props) }
        .map_err(|error| error.to_string())?;
    // SAFETY: grayscale avoids ClearType fringes on the theme background.
    unsafe { target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
    app.target = Some(target);
    Ok(())
}

fn apply_frame(hwnd: HWND, dark: bool) {
    let dark_value: BOOL = dark.into();
    let corner = DWMWCP_ROUND;
    // SAFETY: both attributes are documented DWM window attributes. Failure is cosmetic.
    unsafe {
        let _dark = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_value as *const BOOL as *const core::ffi::c_void,
            std::mem::size_of::<BOOL>() as u32,
        );
        let _corner = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const DWM_WINDOW_CORNER_PREFERENCE as *const core::ffi::c_void,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
    }
}

const BENCH_FRAMES: usize = 180;
const WARMUP_FRAMES: usize = 30;
const BENCH_REPORT: &str = r"E:\free\BatteryTray\ui-kit\target\bench-report.txt";

struct Sample {
    paint_ms: f64,
    present_ms: f64,
    text_ms: f64,
    shadow_ms: f64,
    body_ms: f64,
}

#[derive(Clone, Copy)]
enum Scene {
    Idle,
    Scroll,
    Nav,
}

fn bench(hwnd: HWND) -> Result<(), String> {
    // SAFETY: this process has no console because the crate is a Windows subsystem binary.
    let _console = unsafe { AllocConsole() };
    paint::meter_set(true);
    let freq = qpc_hz();
    for _ in 0..WARMUP_FRAMES {
        bench_frame(hwnd, freq)?;
    }
    settle();
    let idle = collect(hwnd, freq, Scene::Idle)?;
    let scroll = collect(hwnd, freq, Scene::Scroll)?;
    let nav = collect(hwnd, freq, Scene::Nav)?;
    let (px_w, px_h) = client_px(hwnd);
    let dpi = APP.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|app| app.render_dpi)
            .unwrap_or(96)
    });
    let report = format!(
        "client={px_w}x{px_h} dpi={dpi} frames={BENCH_FRAMES} warmup={WARMUP_FRAMES}\n{}\n{}\n{}\n",
        summarize("idle", &idle),
        summarize("scroll", &scroll),
        summarize("nav", &nav),
    );
    std::fs::write(BENCH_REPORT, &report).map_err(|error| error.to_string())?;
    println!("{report}");
    Ok(())
}

fn settle() {
    APP.with(|slot| {
        if let Some(app) = slot.borrow_mut().as_mut() {
            app.gallery.frame(Instant::now(), 2.0);
        }
    });
}

fn collect(hwnd: HWND, freq: f64, scene: Scene) -> Result<Vec<Sample>, String> {
    let mut samples = Vec::with_capacity(BENCH_FRAMES);
    for index in 0..BENCH_FRAMES {
        drive(scene, index as u32);
        samples.push(bench_frame(hwnd, freq)?);
    }
    Ok(samples)
}

fn drive(scene: Scene, index: u32) {
    APP.with(|slot| {
        let mut binding = slot.borrow_mut();
        let Some(app) = binding.as_mut() else {
            return;
        };
        match scene {
            Scene::Idle => {}
            Scene::Scroll => app.gallery.bench_scroll_ratio(index as f32 / 179.0),
            Scene::Nav => {
                if index % 30 == 0 {
                    app.gallery.bench_nav((index / 30) as usize + 1);
                }
                app.gallery.frame(Instant::now(), 1.0 / 60.0);
            }
        }
    });
}

fn bench_frame(hwnd: HWND, freq: f64) -> Result<Sample, String> {
    APP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let app = guard.as_mut().ok_or_else(|| "窗口状态丢失".to_owned())?;
        ensure_target(app, hwnd)?;
        let target = app
            .target
            .clone()
            .ok_or_else(|| "绘制目标丢失".to_owned())?;
        let (px_w, px_h) = client_px(hwnd);
        let width = to_dip(px_w as i32, app.render_dpi);
        let height = to_dip(px_h as i32, app.render_dpi);
        paint::meter_reset();
        // SAFETY: EndDraw below balances this BeginDraw on the same target.
        unsafe { target.BeginDraw() };
        let started = qpc_now();
        app.gallery.paint(&target, &app.fonts, width, height);
        let painted = qpc_now();
        // SAFETY: balances BeginDraw. Failure means the device was lost.
        let presented = unsafe { target.EndDraw(None, None) };
        let ended = qpc_now();
        if presented.is_err() {
            app.target = None;
            paint::drop_brushes();
            return Err("EndDraw 失败".to_owned());
        }
        let (text_ns, shadow_ns, body_ns) = paint::meter_parts();
        Ok(Sample {
            paint_ms: ticks_ms(painted - started, freq),
            present_ms: ticks_ms(ended - painted, freq),
            text_ms: text_ns as f64 / 1_000_000.0,
            shadow_ms: shadow_ns as f64 / 1_000_000.0,
            body_ms: body_ns as f64 / 1_000_000.0,
        })
    })
}

fn qpc_now() -> i64 {
    let mut ticks = 0i64;
    // SAFETY: ticks is a local. A failure leaves zero, which the report will show as a flat line.
    let _read = unsafe { QueryPerformanceCounter(&mut ticks) };
    ticks
}

fn qpc_hz() -> f64 {
    let mut freq = 0i64;
    // SAFETY: freq is a local. Zero means the counter is unavailable.
    let _read = unsafe { QueryPerformanceFrequency(&mut freq) };
    if freq > 0 {
        freq as f64
    } else {
        1.0
    }
}

fn ticks_ms(delta: i64, freq: f64) -> f64 {
    delta as f64 * 1000.0 / freq
}

fn summarize(name: &str, samples: &[Sample]) -> String {
    let paint = column(samples, |sample| sample.paint_ms);
    let present = column(samples, |sample| sample.present_ms);
    let text = average(samples, |sample| sample.text_ms);
    let shadow = average(samples, |sample| sample.shadow_ms);
    let body = average(samples, |sample| sample.body_ms);
    let mid = percentile(&paint, 0.50);
    let share = |part: f64| {
        if mid > 0.0 {
            part / mid * 100.0
        } else {
            0.0
        }
    };
    format!(
        "{name} {}\n{name} {}\n{name} text_avg={text:.3} shadow_avg={shadow:.3} body_avg={body:.3} text_share={:.1}% shadow_share={:.1}% body_share={:.1}%",
        stat_line("paint", &paint),
        stat_line("present", &present),
        share(text),
        share(shadow),
        share(body),
    )
}

fn column(samples: &[Sample], pick: impl Fn(&Sample) -> f64) -> Vec<f64> {
    let mut values: Vec<f64> = samples.iter().map(pick).collect();
    values.sort_by(|left, right| left.total_cmp(right));
    values
}

fn stat_line(name: &str, sorted: &[f64]) -> String {
    format!(
        "{name} n={} min={:.3} p50={:.3} p95={:.3} max={:.3}",
        sorted.len(),
        sorted.first().copied().unwrap_or(0.0),
        percentile(sorted, 0.50),
        percentile(sorted, 0.95),
        sorted.last().copied().unwrap_or(0.0),
    )
}

fn percentile(sorted: &[f64], portion: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = (portion * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

fn average(samples: &[Sample], pick: impl Fn(&Sample) -> f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.iter().map(pick).sum::<f64>() / samples.len() as f64
}
