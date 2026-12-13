//! Product window runner. The gallery keeps its own host so --bench stays put.
//! This loop is the same clock: wait on the frame timer, then paint in DIP.

use crate::geom::{physical, to_dip};
use crate::paint::{self, Fonts};
use crate::theme::system_light;
use std::cell::RefCell;
use std::time::Instant;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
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
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
    TIMER_ALL_ACCESS,
};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW,
    GetSystemMetrics, KillTimer, LoadCursorW, MsgWaitForMultipleObjectsEx, PeekMessageW,
    PostQuitMessage, RegisterClassW, SetCursor, SetTimer, SetWindowPos, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, HMENU, IDC_ARROW, IDC_HAND, MINMAXINFO, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_SHOW, WINDOW_EX_STYLE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_QUIT, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSW,
    WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
};

const IDLE_TIMER: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_CHAR: u32 = 0x0102;
const WM_IME_CHAR: u32 = 0x0286;
const WM_CTLCOLOREDIT: u32 = 0x0133;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static PACER: RefCell<Option<FramePacer>> = const { RefCell::new(None) };
    static BEAT: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static WINDOW: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

struct App {
    scene: Option<Box<dyn Scene>>,
    factory: ID2D1Factory,
    fonts: Fonts,
    target: Option<ID2D1HwndRenderTarget>,
    render_dpi: u32,
    last_tick: Instant,
    tracking: bool,
    dark_frame: bool,
    design: (f32, f32),
}

/// A page the product window can drive. Gallery does not use this; it keeps host.rs.
pub trait Scene {
    fn title(&self) -> &str;
    fn class_name(&self) -> &str;
    fn design_size(&self) -> (f32, f32);
    /// Smallest outer size in DIP. The window proc scales this by the current DPI.
    fn min_size(&self) -> (f32, f32) {
        (720.0, 480.0)
    }
    fn attach(&mut self, hwnd: isize);
    fn set_dpi(&mut self, dpi: u32);
    fn set_system_light(&mut self, light: bool);
    fn hand_cursor(&self) -> bool;
    fn dark_caption(&self) -> bool;
    fn frame(&mut self, dt: f32) -> bool;
    fn wants_frames(&self) -> bool;
    fn pointer_move(&mut self, x: f32, y: f32) -> bool;
    fn pointer_leave(&mut self);
    fn pointer_down(&mut self, x: f32, y: f32) -> bool;
    fn pointer_up(&mut self, x: f32, y: f32) -> bool;
    fn wheel(&mut self, delta: i32);
    fn key(&mut self, vk: u16, shift: bool) -> bool;
    fn insert_char(&mut self, ch: char) -> bool;
    fn paint(&mut self, target: &ID2D1HwndRenderTarget, fonts: &Fonts, w: f32, h: f32);
    fn idle(&mut self) -> bool {
        false
    }
    fn needs_flush(&self) -> bool {
        false
    }
    fn flush(&mut self) {}
    fn child_brush(&self) -> isize {
        0
    }
    /// Caption colors. Called after EndDraw so a DWM update cannot stall the client paint.
    fn sync_caption(&mut self, _hwnd: isize) {}
    /// Called after EndDraw and caption sync. `at` is the EndDraw instant, before caption work.
    /// Return true to close the window.
    fn on_presented(&mut self, _at: Instant) -> bool {
        false
    }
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

    /// The one-shot timer has signaled. The next [`arm`] must schedule a new beat.
    fn note_fired(&self) {
        self.armed.set(false);
    }

    fn arm(&self, micros: i64) {
        // A pending beat already has a deadline. Resetting it from a mouse move
        // or a nested invalidate pushes that deadline out, so the animation
        // freezes for the whole burst and then continues — the mid-transition hitch.
        if self.armed.get() {
            return;
        }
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
        // SAFETY: a null due time cancels the pending beat. Leaving it signaled would spin the pump.
        let cancelled =
            unsafe { SetWaitableTimer(self.timer, std::ptr::null(), 0, None, None, false) };
        if cancelled.is_err() {
            self.arm(600_000_000);
        }
    }
}

pub fn run_scene(mut scene: Box<dyn Scene>) -> Result<(), String> {
    enable_dpi();
    let dpi = primary_dpi();
    scene.set_dpi(dpi);
    scene.set_system_light(system_light());
    let design = scene.design_size();
    let title = scene.title().to_owned();
    let class_name = scene.class_name().to_owned();
    let hwnd = create_window(&class_name, &title, design, dpi)?;
    scene.attach(hwnd.0 as isize);
    let (factory, fonts) = create_draw()?;
    let pacer = FramePacer::open().map_err(|error| error.to_string())?;
    BEAT.with(|slot| slot.set(pacer.timer.0 as isize));
    WINDOW.with(|slot| slot.set(hwnd.0 as isize));
    pacer.arm(frame_micros());
    PACER.with(|slot| *slot.borrow_mut() = Some(pacer));
    let render_dpi = window_dpi(hwnd);
    scene.set_dpi(render_dpi);
    APP.with(|slot| {
        *slot.borrow_mut() = Some(App {
            scene: Some(scene),
            factory,
            fonts,
            target: None,
            render_dpi,
            last_tick: Instant::now(),
            tracking: false,
            dark_frame: false,
            design,
        });
    });
    // SAFETY: the window was just created on this thread.
    let shown = unsafe { ShowWindow(hwnd, SW_SHOW) };
    let _visible = shown.as_bool();
    apply_dpi(hwnd, design, render_dpi, None);
    apply_frame(hwnd, !system_light());
    pump()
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
    // SAFETY: hwnd is the studio window, already created.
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

fn create_window(
    class_name: &str,
    title: &str,
    design: (f32, f32),
    dpi: u32,
) -> Result<HWND, String> {
    let class = wide(class_name);
    let title = wide(title);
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
    // SAFETY: a zero atom means the class is already registered, which is fine on a second open.
    let _atom = unsafe { RegisterClassW(&window_class) };
    let (width, height) = outer_size(design.0, design.1, dpi);
    let (x, y) = center(width, height);
    // SAFETY: the class name and title are NUL-terminated and outlive the call.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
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
            let status = unsafe {
                MsgWaitForMultipleObjectsEx(
                    Some(&handles),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            if status == WAIT_OBJECT_0 {
                PACER.with(|slot| {
                    if let Some(pacer) = slot.borrow().as_ref() {
                        pacer.note_fired();
                    }
                });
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
            flush_scene();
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
        flush_scene();
    }
}

fn flush_scene() {
    let needs = APP.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|app| app.scene.as_ref().is_some_and(|scene| scene.needs_flush()))
    });
    if !needs {
        return;
    }
    let mut scene = APP.with(|slot| slot.borrow_mut().as_mut().and_then(|app| app.scene.take()));
    if let Some(scene) = scene.as_mut() {
        scene.flush();
    }
    APP.with(|slot| {
        if let Some(app) = slot.borrow_mut().as_mut() {
            if app.scene.is_none() {
                app.scene = scene;
            }
        }
    });
    let raw = WINDOW.with(std::cell::Cell::get);
    if raw != 0 {
        invalidate(HWND(raw as *mut core::ffi::c_void));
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
    // SAFETY: system metrics are process-wide screen sizes.
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    // SAFETY: reads a global screen metric; the call takes no pointers.
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    width = width.min(screen_w - 48).max(640);
    height = height.min(screen_h - 64).max(480);
    (width, height)
}

fn center(width: i32, height: i32) -> (i32, i32) {
    // SAFETY: system metrics are process-wide screen sizes.
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    // SAFETY: reads a global screen metric; the call takes no pointers.
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    ((screen_w - width) / 2, (screen_h - height) / 2)
}

fn apply_dpi(hwnd: HWND, design: (f32, f32), dpi: u32, origin: Option<RECT>) {
    let (width, height) = outer_size(design.0, design.1, dpi);
    let (x, y) = if let Some(rect) = origin {
        (rect.left, rect.top)
    } else {
        center(width, height)
    };
    // SAFETY: hwnd is the studio window. SWP_NOZORDER keeps the z-order.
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
    // SAFETY: the device context is the screen. 60 is the fallback.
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
    (
        (rect.right - rect.left).max(0) as u32,
        (rect.bottom - rect.top).max(0) as u32,
    )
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
        PACER.with(|slot| *slot.borrow_mut() = None);
        // SAFETY: this window is closing.
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_CTLCOLOREDIT {
        // Showing a child edit sends this message while paint still holds the scene.
        let brush = APP.with(|slot| {
            slot.try_borrow()
                .ok()
                .and_then(|guard| {
                    guard
                        .as_ref()
                        .and_then(|app| app.scene.as_ref())
                        .map(|scene| scene.child_brush())
                })
                .unwrap_or(0)
        });
        if brush != 0 {
            return LRESULT(brush);
        }
    }
    if msg == WM_PAINT {
        paint_window(hwnd);
        return LRESULT(0);
    }
    if msg == WM_TIMER {
        let dirty = APP.with(|slot| {
            slot.borrow_mut()
                .as_mut()
                .and_then(|app| app.scene.as_mut())
                .is_some_and(|scene| scene.idle())
        });
        if dirty {
            invalidate(hwnd);
        }
        return LRESULT(0);
    }
    if msg == WM_GETMINMAXINFO {
        // SAFETY: queries the dpi of a window this module created.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let dpi = if dpi >= 96 { dpi } else { 96 };
        let (width, height) = APP.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|app| app.scene.as_ref())
                .map(|scene| scene.min_size())
                .unwrap_or((720.0, 480.0))
        });
        let info = lparam.0 as *mut MINMAXINFO;
        if !info.is_null() {
            // SAFETY: Windows passes a valid MINMAXINFO for this message on this thread.
            unsafe {
                (*info).ptMinTrackSize = POINT {
                    x: (width * dpi as f32 / 96.0).round() as i32,
                    y: (height * dpi as f32 / 96.0).round() as i32,
                };
            }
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
        let light = system_light();
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                if let Some(scene) = app.scene.as_mut() {
                    scene.set_system_light(light);
                }
            }
        });
        invalidate(hwnd);
        return LRESULT(0);
    }
    if msg == WM_SETCURSOR {
        let hand = APP.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|app| app.scene.as_ref())
                .is_some_and(|scene| scene.hand_cursor())
        });
        if hand {
            // SAFETY: IDC_HAND is a shared system cursor.
            if let Ok(cursor) = unsafe { LoadCursorW(None, IDC_HAND) } {
                // SAFETY: the cursor outlives the call.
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

fn on_dpi(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
    let dpi = (wparam.0 as u32) & 0xffff;
    let dpi = if dpi >= 96 { dpi } else { 96 };
    // SAFETY: WM_DPICHANGED passes a pointer to a suggested RECT, valid for this call.
    let suggested = unsafe { *(lparam.0 as *const RECT) };
    APP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(app) = guard.as_mut() else { return };
        app.render_dpi = dpi;
        app.target = None;
        paint::drop_brushes();
        if let Some(scene) = app.scene.as_mut() {
            scene.set_dpi(dpi);
        }
        let design = app.design;
        drop(guard);
        apply_dpi(hwnd, design, dpi, Some(suggested));
    });
    invalidate(hwnd);
}

fn handle_input(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) {
    let dpi = APP.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|app| app.render_dpi)
            .unwrap_or(96)
    });
    let (x, y) = pointer(lparam, dpi);
    let dirty = APP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(app) = guard.as_mut() else {
            return false;
        };
        let Some(scene) = app.scene.as_mut() else {
            return false;
        };
        match msg {
            WM_MOUSEMOVE => {
                if !app.tracking {
                    let mut event = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    // SAFETY: event is a local describing this window.
                    let _tracked = unsafe { TrackMouseEvent(&mut event) };
                    app.tracking = true;
                }
                scene.pointer_move(x, y)
            }
            WM_MOUSELEAVE => {
                app.tracking = false;
                scene.pointer_leave();
                true
            }
            WM_LBUTTONDOWN => {
                // SAFETY: hwnd is the studio window. Focusing it lets Esc reach us.
                let _focused = unsafe { SetFocus(hwnd) };
                // SAFETY: capture stays until button up.
                unsafe { SetCapture(hwnd) };
                scene.pointer_down(x, y)
            }
            WM_LBUTTONUP => {
                // SAFETY: capture was taken on button down.
                let _released = unsafe { ReleaseCapture() };
                scene.pointer_up(x, y)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
                scene.wheel(delta);
                true
            }
            WM_KEYDOWN => {
                let shift = (wparam.0 & 0x10) != 0;
                scene.key(wparam.0 as u16, shift)
            }
            WM_CHAR | WM_IME_CHAR => {
                let ch = char::from_u32(wparam.0 as u32).unwrap_or('\0');
                if ch == '\0' || ch.is_control() {
                    false
                } else {
                    scene.insert_char(ch)
                }
            }
            _ => false,
        }
    });
    if dirty
        || APP.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|app| app.scene.as_ref())
                .is_some_and(|scene| scene.wants_frames())
        })
    {
        invalidate(hwnd);
    }
}

fn tick(hwnd: HWND) {
    let now = Instant::now();
    let still = APP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(app) = guard.as_mut() else {
            return false;
        };
        let elapsed = now.saturating_duration_since(app.last_tick).as_secs_f32();
        // After idle, one frame step. The accumulated gap would jump the first pose.
        let dt = if elapsed > 0.05 {
            1.0 / 60.0
        } else {
            elapsed.clamp(0.008, 0.05)
        };
        app.last_tick = now;
        app.scene.as_mut().is_some_and(|scene| scene.frame(dt))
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
        let Some(app) = guard.as_mut() else { return };
        if let Some(target) = app.target.clone() {
            let size = D2D_SIZE_U {
                width: w,
                height: h,
            };
            // SAFETY: size is the current client area of this target's window.
            if unsafe { target.Resize(&size) }.is_ok() {
                // SAFETY: dpi matches the window that owns the target.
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
    let quit = APP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(app) = guard.as_mut() else {
            return false;
        };
        if ensure_target(app, hwnd).is_err() {
            return false;
        }
        let Some(target) = app.target.clone() else {
            return false;
        };
        let (px_w, px_h) = client_px(hwnd);
        // SAFETY: both pointers are locals and outlive the call.
        let mut used = 0.0f32;
        let mut ignored = 0.0f32;
        // SAFETY: fills two out-parameters of a render target owned by this app.
        unsafe { target.GetDpi(&mut used, &mut ignored) };
        let dpi = if used >= 96.0 {
            used.round() as u32
        } else {
            app.render_dpi.max(96)
        };
        // SAFETY: force the target onto the DPI we lay out with, so the right edge stays on screen.
        unsafe { target.SetDpi(dpi as f32, dpi as f32) };
        if dpi != app.render_dpi {
            app.render_dpi = dpi;
            if let Some(scene) = app.scene.as_mut() {
                scene.set_dpi(dpi);
            }
        }
        let width = to_dip(px_w as i32, dpi);
        let height = to_dip(px_h as i32, dpi);
        // SAFETY: BeginDraw and EndDraw are paired. The target belongs to this window.
        unsafe { target.BeginDraw() };
        if let Some(scene) = app.scene.as_mut() {
            scene.paint(&target, &app.fonts, width, height);
        }
        // SAFETY: balances BeginDraw. A failure means the device was lost; drop the target.
        let presented = if unsafe { target.EndDraw(None, None) }.is_err() {
            app.target = None;
            paint::drop_brushes();
            None
        } else {
            // Stamp before DWM so caption work lands in the next present interval.
            Some(Instant::now())
        };
        // DWM updates are synchronous. Calling them between BeginDraw and EndDraw
        // stalls the frame still on screen — the theme fade hitched once, at the
        // moment dark flipped past 0.5.
        let dark = app.scene.as_ref().is_some_and(|scene| scene.dark_caption());
        if dark != app.dark_frame {
            app.dark_frame = dark;
            apply_frame(hwnd, dark);
        }
        if let Some(scene) = app.scene.as_mut() {
            scene.sync_caption(hwnd.0 as isize);
        }
        presented.is_some_and(|at| {
            app.scene
                .as_mut()
                .is_some_and(|scene| scene.on_presented(at))
        })
    });
    if quit {
        // SAFETY: this window's thread owns the message queue.
        unsafe { PostQuitMessage(0) };
    }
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
    // SAFETY: hwnd is the studio window. Both property structs outlive the call.
    let target = unsafe { app.factory.CreateHwndRenderTarget(&render, &hwnd_props) }
        .map_err(|error| error.to_string())?;
    // SAFETY: grayscale avoids ClearType fringes on the theme background.
    unsafe { target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
    app.target = Some(target);
    Ok(())
}

fn apply_frame(hwnd: HWND, dark: bool) {
    let dark_value: windows::Win32::Foundation::BOOL = dark.into();
    let corner = DWMWCP_ROUND;
    // SAFETY: both attributes are documented DWM window attributes. Failure is cosmetic.
    unsafe {
        let _dark = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_value as *const windows::Win32::Foundation::BOOL as *const core::ffi::c_void,
            std::mem::size_of::<windows::Win32::Foundation::BOOL>() as u32,
        );
        let _corner = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const DWM_WINDOW_CORNER_PREFERENCE as *const core::ffi::c_void,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
    }
}
