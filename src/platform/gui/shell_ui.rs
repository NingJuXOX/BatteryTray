//! Direct2D studio window.
//!
//! The layout is a rail and three pages. Text entry
//! stays in child edit controls so the IME works. Everything else is drawn
//! with Direct2D and DirectWrite. Device, tray, and snapshot work still goes
//! through `studio::Session`.

use super::studio::Session;
use crate::error::{BatteryTrayError, Result};
use crate::platform::shell;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT,
    WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1Factory, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateRoundRectRgn, CreateSolidBrush,
    DeleteDC, DeleteObject, EndPaint, EnumDisplaySettingsW, InvalidateRect, SelectObject,
    SetBkColor, SetTextColor, SetWindowRgn, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DEVMODEW, DIB_RGB_COLORS,
    ENUM_CURRENT_SETTINGS, FW_NORMAL, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
    TIMER_ALL_ACCESS,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW,
    GetParent, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsWindowVisible,
    KillTimer, LoadCursorW, MessageBoxW, MsgWaitForMultipleObjectsEx, PeekMessageW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
    ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_WNDPROC, IDC_ARROW, IDC_HAND,
    MB_ICONQUESTION, MB_YESNO, MINMAXINFO, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
    SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_KILLFOCUS, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_QUIT, WM_SETCURSOR,
    WM_SETFOCUS, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
    WS_OVERLAPPEDWINDOW,
};

/// 高精度帧节拍器。
///
/// `SetTimer` 的量子在本机实测固定在 15.5 毫秒（约 64 帧），`timeBeginPeriod(1)`
/// 也压不下去，所以靠它驱动动画时动画永远走不到 64 帧以上；在 280 赫兹的屏上
/// 就表现为 14/28 毫秒交替的抖动，看起来是「卡」。可等待定时器的实测精度是
/// 0.5 毫秒，动画期间改由它排帧，帧间隔就不再被系统量子绑死。
struct FramePacer {
    timer: HANDLE,
    /// 是否排过拍。空闲 tick 每 400 毫秒都会调 disarm，
    /// 没排过拍就直接返回，避免重复取消把日志刷满。
    armed: std::cell::Cell<bool>,
}

impl FramePacer {
    fn open() -> Option<Self> {
        // SAFETY: no attributes, unnamed, no completion routine; the handle is closed in `Drop`.
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok()?;
        Some(Self {
            timer,
            armed: std::cell::Cell::new(false),
        })
    }

    fn arm(&self, micros: u32) {
        // 负的到期时间是相对时间，单位 100 纳秒。
        let due = -i64::from(micros.max(1000)) * 10;
        // SAFETY: timer is a live waitable timer owned by this struct.
        let res = unsafe { SetWaitableTimer(self.timer, &due, 0, None, None, BOOL::from(false)) };
        let ok = res.is_ok();
        noted_result(res, "设置帧节拍");
        if ok {
            self.armed.set(true);
        }
    }

    fn disarm(&self) {
        // 空闲 tick 每 400 毫秒都会走到这里：没排过拍就不必取消，
        // 重复取消既无意义又会把日志刷满。
        if !self.armed.get() {
            return;
        }
        self.armed.set(false);
        // SAFETY: a null due time only cancels the timer; nothing else is touched.
        let res = unsafe {
            SetWaitableTimer(self.timer, std::ptr::null(), 0, None, None, BOOL::from(false))
        };
        if let Err(error) = res {
            // 取消失败时定时器可能停在已触发状态，消息循环会对着已信号的句柄空转；
            // 改排一个 600 秒后的远拍兜底，并只记一次失败，避免刷屏。
            self.arm(600_000_000);
            static WARNED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                crate::diag!("停止帧节拍 失败：{error}，已改排 600 秒远拍兜底");
            }
        }
    }
}

impl Drop for FramePacer {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateWaitableTimerExW and nothing waits on it now.
        noted_result(unsafe { CloseHandle(self.timer) }, "关闭帧节拍器");
    }
}

thread_local! {
    /// 节拍器的句柄值，0 表示没有。消息循环每轮读一次，避免为等待去借用整个 App。
    static BEAT: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static PACER: RefCell<Option<FramePacer>> = const { RefCell::new(None) };
    /// 每个输入框最近一次放置的逻辑矩形与可见性，焦点圆环描边时复用。
    static EDIT_BOXES: RefCell<Vec<(isize, Rect, bool)>> = const { RefCell::new(Vec::new()) };
    /// Subclassed EDIT child windows: (handle, original system wndproc value), used by the subclass proc to forward messages.
    static EDIT_ORIG: RefCell<Vec<(isize, isize)>> = const { RefCell::new(Vec::new()) };
}

/// 记下输入框的逻辑矩形，paint 里按句柄比对焦点后描圆环。
fn record_box(hwnd: HWND, rect: Rect, visible: bool) {
    let key = hwnd.0 as isize;
    EDIT_BOXES.with(|slot| {
        let mut list = slot.borrow_mut();
        if let Some(entry) = list.iter_mut().find(|(h, _, _)| *h == key) {
            entry.1 = rect;
            entry.2 = visible;
        } else {
            list.push((key, rect, visible));
        }
    });
}

/// 当前主显示器的刷新率，取不到就按 60 算。
fn display_hz() -> u32 {
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: mode is a local whose dmSize is filled in, and a null device name means the display.
    let got = unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut mode) };
    if got.as_bool() && (30..=500).contains(&mode.dmDisplayFrequency) {
        mode.dmDisplayFrequency
    } else {
        60
    }
}

/// 动画期间两帧的间隔。帧率取刷新率的整数分之一，每帧都落在同一条扫描线上。
fn frame_micros() -> u32 {
    static ONCE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ONCE.get_or_init(|| {
        // 帧率取刷新率的整数分之一：只有这样每一帧才落在同一条扫描线上，
        // 间隔才是常数。上限 72 是因为实测在这个面板上 140 帧画不完，
        // 每隔一帧就欠一次，反而把 14/28 交替换了个样子。
        let hz = display_hz();
        let mut divisor = 1;
        while divisor < 8 && hz / divisor > 72 {
            divisor += 1;
        }
        let fps = (hz / divisor).max(30);
        (1_000_000 / fps).max(4_000)
    })
}

const RAIL: f32 = 92.0;
const CARD_RADIUS: f32 = 10.0;
const CONTROL_RADIUS: f32 = 6.0;
const TIMER_ID: usize = 1;
/// Frame-pacing timer for the focus ring animation, separated from the main 400ms beat.
const RING_TIMER_ID: usize = 2;
const WM_CTLCOLOREDIT: u32 = 0x0133;
const WM_CTLCOLORSTATIC: u32 = 0x0138;
const WM_SETFONT: u32 = 0x0030;
const ES_MULTILINE: u32 = 0x0004;
const ES_AUTOHSCROLL: u32 = 0x0080;
const ES_READONLY: u32 = 0x0800;
const SWP_SHOWWINDOW: u32 = 0x0040;
const SWP_HIDEWINDOW: u32 = 0x0080;

/// 编辑框用的画刷和两种颜色。子编辑框会在父窗口绘制期间同步发来 WM_CTLCOLOREDIT，
/// 那时 APP 正被可变借用，所以这里单独留一份只读副本，不去碰 APP。
#[derive(Clone, Copy)]
struct EditLook {
    brush: HBRUSH,
    text: COLORREF,
    back: COLORREF,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static EDIT_LOOK: RefCell<EditLook> = RefCell::new(EditLook {
        brush: HBRUSH::default(),
        text: COLORREF(0),
        back: COLORREF(0),
    });
    /// 画刷按颜色缓存。原先每条图元都新建一支画刷，一帧下来上百次分配，
    /// 动画就卡在这个开销上；颜色种类固定，缓存后每帧只剩绘图本身。
    static BRUSHES: RefCell<Vec<(u32, ID2D1SolidColorBrush)>> = const { RefCell::new(Vec::new()) };
    /// DrawText 要一段 UTF-16，一帧要画几十段文字，每段都新建一个 Vec 太浪费。
    /// 复用同一块缓冲，画完就清空，长度也保留下来。
    static WIDE: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

struct Palette {
    dark: bool,
    bg: [u8; 3],
    rail: [u8; 3],
    card: [u8; 3],
    card_hover: [u8; 3],
    control: [u8; 3],
    control_hover: [u8; 3],
    text: [u8; 3],
    muted: [u8; 3],
    line: [u8; 3],
    accent: [u8; 3],
    accent_ink: [u8; 3],
    warn: [u8; 3],
    bad: [u8; 3],
    charge: [u8; 3],
}

#[derive(Clone, Copy, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

#[derive(Clone)]
enum Hit {
    Page(&'static str),
    Refresh,
    Add,
    Open(String),
    ChipEnabled(String),
    ChipTray(String),
    Theme(&'static str),
    Accent([u8; 3]),
    IntervalApply,
    LowApply,
    Autostart(bool),
    OpenTarget(&'static str),
    Focus(String),
    Candidate(usize),
    AcceptPick,
    Job(&'static str),
    Check,
    Save,
    Delete,
    Prompt,
    PickIcon,
    IconKind(String),
    ToggleForm(&'static str),
    Method(bool),
    Back,
    Next,
    Paste,
}

/// 弹窗类动作不能在 `APP` 被可变借用的时候做：对话框会自己跑消息循环，
/// 再进入 `wndproc` 就会撞上 `RefCell already mutably borrowed`。
#[derive(Clone, Copy)]
enum Pending {
    PickIcon,
    Delete,
    Open(&'static str),
}

#[derive(Clone)]
struct Card {
    key: String,
    name: String,
    status: String,
    percent: Option<u8>,
    charging: bool,
    enabled: bool,
    tray: bool,
    icon: String,
    art: String,
}

#[derive(Clone)]
struct Candidate {
    name: String,
    evidence: String,
    seed: String,
    vid: u64,
    pid: u64,
    interfaces: u64,
}

/// 离屏 DIB。D2D 只往这块内存里画，画完再拷到窗口 DC。
///
/// 直接绑窗口 DC 的话，每次 BeginDraw / EndDraw 都要经过显示设备那一条路径，
/// 实测单帧稳定吃掉 9 ms（内容绘制只占 0.35 ms）。绑内存 DC 之后这两步
/// 退化成纯内存光栅化，剩下的一次拷贝可以按脏区裁剪。
struct MemSurface {
    dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    width: i32,
    height: i32,
}

impl MemSurface {
    fn create(width: i32, height: i32) -> Option<Self> {
        // SAFETY: no options; the returned DC is owned by us and freed in Drop.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return None;
        }
        let header = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // 负高度 = 自上而下，Y 轴和 D2D 一致。
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let info = BITMAPINFO {
            bmiHeader: header,
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        // SAFETY: info is a valid description; bits receives the pixel pointer.
        let dib =
            unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0) };
        let Ok(dib) = dib else {
            // SAFETY: dc was created above and is not used afterwards.
            let _result = unsafe { DeleteDC(dc) };
            return None;
        };
        // SAFETY: pixel pointer is checked before the surface is used.
        if bits.is_null() {
            // SAFETY: both handles were created above and are unused here.
            let _result = unsafe { DeleteObject(HGDIOBJ(dib.0)) };
            // SAFETY: as above.
            let _result = unsafe { DeleteDC(dc) };
            return None;
        }
        // SAFETY: dc is our private memory DC; the old bitmap is restored in Drop.
        let old = unsafe { SelectObject(dc, HGDIOBJ(dib.0)) };
        Some(Self {
            dc,
            dib,
            old,
            width,
            height,
        })
    }

    fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }
}

impl Drop for MemSurface {
    fn drop(&mut self) {
        // SAFETY: both handles are ours and are released exactly once here.
        unsafe {
            if !self.old.is_invalid() {
                let _result = SelectObject(self.dc, self.old);
            }
            let _result = DeleteObject(HGDIOBJ(self.dib.0));
            let _result = DeleteDC(self.dc);
        }
    }
}

struct Painter {
    factory: ID2D1Factory,
    _write: IDWriteFactory,
    target: Option<ID2D1DCRenderTarget>,
    /// 缓存的 ID2D1RenderTarget 转换结果。每帧 QueryInterface 一次纯属浪费。
    render: Option<ID2D1RenderTarget>,
    /// 上一次绑定过的 DC 与矩形。BeginPaint 每次返回同一个 DC，
    /// 尺寸不变时重复 BindDC 会让 D2D 丢掉内部表面重新分配。
    last_dc: Option<HDC>,
    last_rect: Option<RECT>,
    /// 离屏像素缓冲，D2D 画在这里，再由 blit 拷到窗口。
    mem: Option<MemSurface>,
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    small: IDWriteTextFormat,
    percent: IDWriteTextFormat,
    button: IDWriteTextFormat,
    center: IDWriteTextFormat,
    small_center: IDWriteTextFormat,
    glyphs: HashMap<String, ID2D1Bitmap>,
}

struct App {
    session: Session,
    hwnd: HWND,
    dpi: u32,
    painter: Painter,
    hits: Vec<(Rect, Hit)>,
    hover: Option<usize>,
    /// 上一帧每个热区的悬停亮度，以及它们对应的矩形，用来在热区列表变化后搬回同一个控件。
    glow: Vec<f32>,
    glow_rects: Vec<Rect>,
    /// 上一次给输入框定位时的布局摘要。布局没变就不必再问一遍系统。
    layout_key: (String, Option<String>, u8, bool, i32, i32, i32, usize, i32),
    /// 最近一次鼠标位置（客户区坐标），重绘后用它重新判定悬停，避免热区列表变化后指向别的控件。
    mouse: (f32, f32),
    press: Option<usize>,
    pressed_at: Instant,
    last_tick: Instant,
    /// 侧栏选中胶囊的位置，切页时在格与格之间滑过去。
    rail_y: f32,
    /// 开机自启开关的滑块位置，在开与关之间滑动。
    auto_knob: f32,
    /// 是否正在「接入新设备」流程里，只有这时才扫可接入设备并提示。
    adding: bool,
    /// 向导当前走的是「AI 分析」还是「JSON 导入」路径。
    ai_flow: bool,
    /// 试读是否已经证明能读到电量；协议页的「下一步」靠它解锁。
    proved: bool,
    /// 选定设备后带上的协议 seed（骨架 JSON）。协议框留空时，提示词/试读/保存仍用它，
    /// 但不显示在框里，免得用户以为已经填好了协议。
    seed: String,
    /// 药丸提示的起始时间和上一次的文字，用来做 2 秒自动消失。
    toast_at: Instant,
    toast_seen: String,
    /// 最近一次绘制时的客户区大小，滚轮用它算可滚动范围。
    /// 当前页最多能滚多远，由内容高度和客户区高度算出来，滚轮按它夹紧。
    max_scroll: f32,
    /// 需要在借出 APP 之后才执行的动作：弹窗会自己跑消息循环，不能在借用里做。
    pending: Option<Pending>,
    scroll: f32,
    appear: f32,
    /// Focus ring animation: current focused window handle, animation start moment, and the old box fading out (rect + start moment).
    ring_focus: Option<isize>,
    ring_at: Option<Instant>,
    ring_lost: Option<(Rect, Instant)>,
    /// 深浅色切换的进度：0 是深色，1 是浅色。换主题时缓动过去，整窗颜色跟着渐变。
    theme_t: f32,
    theme_goal: f32,
    /// 标题栏当前上报给 DWM 的是不是深色，渐变收尾时才对一次，避免每帧重设。
    caption_dark: bool,
    shown_at: Instant,
    /// 最近一次确认窗口可见的时刻。藏起来超过一会儿就释放离屏缓冲。
    seen_visible: Instant,
    last_poll: Instant,
    job: Option<u64>,
    pick: Option<usize>,
    pick_vid: u64,
    pick_pid: u64,
    last_pick: Instant,
    toast: String,
    output: String,
    theme_mode: String,
    accent: [u8; 3],
    cache_path: PathBuf,
    cards: Vec<Card>,
    candidates: Vec<Candidate>,
    icons: Vec<String>,
    interval: u32,
    low_percent: u32,
    autostart: String,
    version: String,
    summary: String,
    sequence: u64,
    stale: bool,
    published_ms: i64,
    /// 上一次上报的布局/内容指纹：序号、卡片数量、每张卡的读数与图标。
    /// 用数值比较代替每轮 `format!` 拼字符串，轮询时不再有堆分配。
    signature: (u64, usize, u64),
    step: u8,
    icon: String,
    enabled: bool,
    tray: bool,
    evidence: String,
    icon_path: String,
    loaded_focus: String,
    name_edit: HWND,
    json_edit: HWND,
    low_edit: HWND,
    interval_edit: HWND,
    output_edit: HWND,
    evidence_edit: HWND,
    expected_edit: HWND,
    driver_edit: HWND,
    font: HFONT,
    edit_brush: HBRUSH,
    edit_color: [u8; 3],
}

pub(crate) fn run(session: Session) -> Result<()> {
    // SAFETY: a null module name returns the handle of this process's executable.
    let instance = unsafe { GetModuleHandleW(None) }
        .map_err(|error| BatteryTrayError::Gui(error.to_string()))?;
    let class_name = wide("BatteryTrayStudioD2D");
    // SAFETY: IDC_ARROW is a shared predefined system cursor.
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }
        .map_err(|error| BatteryTrayError::Gui(error.to_string()))?;
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: HINSTANCE::from(instance),
        hCursor: cursor,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: class_name outlives the process; the cursor is a shared system cursor.
    // A zero atom means registration failed. Creating the window then reports it.
    if unsafe { RegisterClassExW(&class) } == 0 {
        crate::diag!("窗口类注册返回 0，继续尝试创建窗口");
    }
    let title = wide(shell::PANEL_TITLE);
    // SAFETY: class and title are null-terminated and live until the call returns.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            80,
            60,
            super::window_size(1100, 760).0,
            super::window_size(1100, 760).1,
            None,
            None,
            HINSTANCE::from(instance),
            None,
        )
    }
    .map_err(|error| BatteryTrayError::Gui(format!("无法创建窗口：{error}")))?;
    let painter = Painter::open()?;
    let font = edit_font();
    let mut app = App::new(session, hwnd, painter, font);
    app.session.set_hwnd(hwnd.0 as isize);
    super::apply_raw_icon(hwnd.0 as isize);
    app.load_cache();
    app.init_theme();
    app.refresh_state(true);
    app.apply_caption();
    APP.with(|slot| {
        *slot.borrow_mut() = Some(app);
    });
    // SAFETY: hwnd is the window just created on this thread.
    // ShowWindow reports the previous state, not success. A hidden window returns false.
    let _shown = unsafe { ShowWindow(hwnd, SW_SHOW) };
    // 空闲轮询用系统定时器就够：400 毫秒一次，精度无所谓。
    // 动画的帧节拍走下面的高精度定时器，不再依赖 WM_TIMER 的 15.5 毫秒量子。
    // SAFETY: hwnd is this thread's window and the timer id belongs to it.
    let armed = unsafe { SetTimer(hwnd, TIMER_ID, 400, None) };
    if armed == 0 {
        crate::diag!("界面定时器没有启动");
    }
    match FramePacer::open() {
        Some(pacer) => {
            BEAT.with(|slot| slot.set(pacer.timer.0 as isize));
            // 开场淡入从 App::new 就开始了；这里不排第一拍的话，
            // 要等 400 毫秒的系统定时器才第一次 tick，0.20 秒的淡入
            // 早就走完了，用户只看到窗口硬生生出现。
            pacer.arm(frame_micros());
            PACER.with(|slot| *slot.borrow_mut() = Some(pacer));
        }
        None => crate::diag!("高精度帧节拍器没有启动，动画退回系统定时器"),
    }
    let mut message = MSG::default();
    loop {
        let beat = BEAT.with(std::cell::Cell::get);
        if beat != 0 {
            // 同时等「帧到点」和「来消息」，谁先到都立刻回去处理。
            let handles = [HANDLE(beat as *mut core::ffi::c_void)];
            // SAFETY: the slice points at a live waitable timer handle for this call.
            let status = unsafe {
                MsgWaitForMultipleObjectsEx(
                    Some(&handles),
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            if status == WAIT_OBJECT_0 {
                APP.with(|slot| {
                    if let Some(app) = slot.borrow_mut().as_mut() {
                        app.tick();
                    }
                });
            }
            // 把这一轮攒下的消息都处理掉，再回去等下一拍。
            let mut quit = false;
            loop {
                // SAFETY: message is a local and PM_REMOVE hands ownership to us.
                let found = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) };
                if !found.as_bool() {
                    break;
                }
                if message.message == WM_QUIT {
                    quit = true;
                    break;
                }
                // SAFETY: message was filled by PeekMessageW above.
                let _translated = unsafe { TranslateMessage(&message) };
                // SAFETY: message was filled by PeekMessageW above.
                unsafe { DispatchMessageW(&message) };
            }
            if quit {
                break;
            }
            continue;
        }
        // SAFETY: message is a local; a zero result is WM_QUIT, a negative one is an error.
        let status = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if status.0 <= 0 {
            break;
        }
        // SAFETY: message was filled by GetMessageW above.
        // False means this message is not a key message. That is normal, not an error.
        let _translated = unsafe { TranslateMessage(&message) };
        // SAFETY: message was filled by GetMessageW above.
        unsafe { DispatchMessageW(&message) };
    }
    BEAT.with(|slot| slot.set(0));
    PACER.with(|slot| *slot.borrow_mut() = None);
    APP.with(|slot| {
        *slot.borrow_mut() = None;
    });
    Ok(())
}

impl App {
    fn new(session: Session, hwnd: HWND, painter: Painter, font: HFONT) -> Self {
        let cache_path = session.directory().join("ui-cache.json");
        let name_edit = child_edit(hwnd, false, false);
        let json_edit = child_edit(hwnd, true, false);
        let low_edit = child_edit(hwnd, false, false);
        let interval_edit = child_edit(hwnd, false, false);
        let output_edit = child_edit(hwnd, true, true);
        let evidence_edit = child_edit(hwnd, true, false);
        let expected_edit = child_edit(hwnd, false, false);
        let driver_edit = child_edit(hwnd, false, false);
        for edit in [
            name_edit,
            json_edit,
            low_edit,
            interval_edit,
            output_edit,
            evidence_edit,
            expected_edit,
            driver_edit,
        ] {
            if !font.is_invalid() {
                // SAFETY: the font outlives the edits; the edits are children of hwnd.
                unsafe {
                    SendMessageW(edit, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
                };
            }
        }
        Self {
            session,
            hwnd,
            dpi: 96,
            painter,
            hits: Vec::new(),
            hover: None,
            glow: Vec::new(),
            glow_rects: Vec::new(),
            layout_key: (String::new(), None, u8::MAX, false, 0, 0, 0, 0, -1),
            mouse: (0.0, 0.0),
            press: None,
            pressed_at: Instant::now(),
            last_tick: Instant::now(),
            rail_y: 14.0,
            auto_knob: 0.0,
            adding: false,
            toast_at: Instant::now() - Duration::from_secs(9),
            toast_seen: String::new(),
            max_scroll: 0.0,
            pending: None,
            scroll: 0.0,
            appear: 0.0,
            ring_focus: None,
            ring_at: None,
            ring_lost: None,
            theme_t: 0.0,
            theme_goal: 0.0,
            caption_dark: true,
            shown_at: Instant::now(),
            seen_visible: Instant::now(),
            last_poll: Instant::now(),
            job: None,
            pick: None,
            pick_vid: 0,
            pick_pid: 0,
            last_pick: Instant::now() - Duration::from_secs(3),
            toast: String::new(),
            output: String::new(),
            theme_mode: "system".to_owned(),
            accent: [0x3d, 0xbe, 0x7a],
            cache_path,
            cards: Vec::new(),
            candidates: Vec::new(),
            icons: vec!["device".to_owned()],
            interval: 60,
            low_percent: 20,
            autostart: String::new(),
            version: String::new(),
            summary: String::new(),
            sequence: 0,
            stale: false,
            published_ms: 0,
            signature: (u64::MAX, 0, 0),
            step: 0,
            ai_flow: true,
            proved: false,
            seed: String::new(),
            icon: "device".to_owned(),
            enabled: true,
            tray: true,
            evidence: String::new(),
            icon_path: String::new(),
            loaded_focus: "\u{0}".to_owned(),
            name_edit,
            json_edit,
            low_edit,
            interval_edit,
            output_edit,
            evidence_edit,
            expected_edit,
            driver_edit,
            font,
            edit_brush: HBRUSH::default(),
            edit_color: [0, 0, 0],
        }
    }

    /// 当前选的是不是浅色（跟随系统时看系统）。
    fn theme_light(&self) -> bool {
        match self.theme_mode.as_str() {
            "light" => true,
            "dark" => false,
            _ => system_light(),
        }
    }

    /// 开屏时先按当前主题定格，免得浅色主题先闪一帧深色。
    fn init_theme(&mut self) {
        let goal = if self.theme_light() { 1.0 } else { 0.0 };
        self.theme_t = goal;
        self.theme_goal = goal;
        self.caption_dark = goal < 0.5;
    }

    fn palette(&self) -> Palette {
        // Fluent 2 的中性灰阶：浅色是灰白底加纯白卡片，深色是炭灰底加略亮卡片。
        let dark = Palette {
            dark: true,
            bg: [0x20, 0x20, 0x20],
            rail: [0x1b, 0x1b, 0x1b],
            card: [0x2b, 0x2b, 0x2b],
            card_hover: [0x32, 0x32, 0x32],
            control: [0x3d, 0x3d, 0x3d],
            control_hover: [0x47, 0x47, 0x47],
            text: [0xff, 0xff, 0xff],
            muted: [0xc5, 0xc5, 0xc5],
            line: [0x3d, 0x3d, 0x3d],
            accent: self.accent,
            accent_ink: [0xff, 0xff, 0xff],
            warn: [0xfc, 0xd0, 0x4d],
            bad: [0xff, 0x99, 0x9c],
            charge: [0x6f, 0xd3, 0x8b],
        };
        let light = Palette {
            dark: false,
            // 浅色不做纯灰，用 Windows 浅色主题那种偏蓝的雾面底：页面最浅、侧栏略深、
            // 卡片介于两者之间，分隔线也带一点蓝，整体看起来是蓝白而不是暖灰。
            bg: [0xf2, 0xf6, 0xfc],
            rail: [0xe6, 0xee, 0xf8],
            card: [0xfa, 0xfd, 0xff],
            card_hover: [0xef, 0xf5, 0xfd],
            control: [0xf7, 0xfb, 0xff],
            control_hover: [0xe9, 0xf0, 0xfb],
            text: [0x17, 0x22, 0x31],
            muted: [0x51, 0x60, 0x74],
            line: [0xc8, 0xd6, 0xea],
            accent: self.accent,
            accent_ink: [0xff, 0xff, 0xff],
            warn: [0x9d, 0x5d, 0x00],
            bad: [0xc4, 0x2b, 0x1c],
            charge: [0x0f, 0x7b, 0x0f],
        };
        // 换主题时两套配色按 theme_t 逐项插值，整窗是渐变过去的，不是一下跳变。
        let t = self.theme_t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return dark;
        }
        if t >= 1.0 {
            return light;
        }
        Palette {
            dark: t < 0.5,
            bg: mix(dark.bg, light.bg, t),
            rail: mix(dark.rail, light.rail, t),
            card: mix(dark.card, light.card, t),
            card_hover: mix(dark.card_hover, light.card_hover, t),
            control: mix(dark.control, light.control, t),
            control_hover: mix(dark.control_hover, light.control_hover, t),
            text: mix(dark.text, light.text, t),
            muted: mix(dark.muted, light.muted, t),
            line: mix(dark.line, light.line, t),
            accent: self.accent,
            accent_ink: mix(dark.accent_ink, light.accent_ink, t),
            warn: mix(dark.warn, light.warn, t),
            bad: mix(dark.bad, light.bad, t),
            charge: mix(dark.charge, light.charge, t),
        }
    }

    fn load_cache(&mut self) {
        let Ok(text) = std::fs::read_to_string(&self.cache_path) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        if let Some(mode) = value.get("theme").and_then(Value::as_str) {
            if matches!(mode, "system" | "dark" | "light") {
                self.theme_mode = mode.to_owned();
            }
        }
        if let Some(hex) = value.get("accent").and_then(Value::as_str) {
            if let Some(color) = parse_hex(hex) {
                self.accent = color;
            }
        }
    }

    fn save_cache(&self) {
        let value = json!({
            "theme": self.theme_mode,
            "accent": format!("#{:02x}{:02x}{:02x}", self.accent[0], self.accent[1], self.accent[2]),
        });
        if let Ok(text) = serde_json::to_string_pretty(&value) {
            if let Some(parent) = self.cache_path.parent() {
                if std::fs::create_dir_all(parent).is_err() {
                    eprintln!("界面缓存目录创建失败 {}", parent.display());
                }
            }
            if let Err(error) = std::fs::write(&self.cache_path, text) {
                eprintln!("界面缓存写入失败 {}: {error}", self.cache_path.display());
            }
        }
    }

    fn apply_caption(&self) {
        let palette = self.palette();
        let dark: u32 = u32::from(palette.dark);
        let caption = colorref(palette.bg);
        let border = colorref(palette.line);
        let rounded: u32 = 2;
        // SAFETY: hwnd is the live studio window. DWM copies each DWORD during the call.
        unsafe {
            for (attribute, value) in [
                (DWMWA_USE_IMMERSIVE_DARK_MODE, dark),
                (DWMWA_CAPTION_COLOR, caption),
                (DWMWA_BORDER_COLOR, border),
            ] {
                if DwmSetWindowAttribute(
                    self.hwnd,
                    attribute,
                    &value as *const u32 as *const core::ffi::c_void,
                    std::mem::size_of::<u32>() as u32,
                )
                .is_err()
                {
                    // Older builds reject some attributes. The client area still paints.
                }
            }
            if DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &rounded as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            )
            .is_err()
            {
                // Square corners on older Windows are acceptable.
            }
        }
    }

    fn refresh_state(&mut self, force_form: bool) {
        let state = self.session.state();
        if let Some(page) = state.get("page").and_then(Value::as_str) {
            if page != self.session.page() {
                self.session.set_page(page);
                self.scroll = 0.0;
                self.appear = 0.0;
                self.shown_at = Instant::now();
            }
        }
        let next = state
            .get("focus")
            .and_then(Value::as_str)
            .filter(|item| !item.is_empty())
            .map(str::to_owned);
        if next.as_deref() != self.session.focus() {
            self.session.set_focus(next);
        }
        self.sequence = state.get("sequence").and_then(Value::as_u64).unwrap_or(0);
        self.stale = state.get("stale").and_then(Value::as_bool).unwrap_or(false);
        self.published_ms = state
            .get("published_ms")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        self.interval = state.get("interval").and_then(Value::as_u64).unwrap_or(60) as u32;
        self.low_percent = state
            .get("low_percent")
            .and_then(Value::as_u64)
            .unwrap_or(20) as u32;
        self.autostart = state
            .get("autostart")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        self.version = state
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        self.summary = state
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if let Some(icons) = state.get("icons").and_then(Value::as_array) {
            let parsed: Vec<String> = icons
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if !parsed.is_empty() {
                self.icons = parsed;
            }
        }
        let readings = state.get("readings").cloned().unwrap_or(Value::Null);
        self.cards = state
            .get("profiles")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| card_from(item, &readings))
                    .collect()
            })
            .unwrap_or_default();
        // 指纹只用来判断「需不需要重排界面」：把每张卡的可见字段折进一个 u64，
        // 卡片的顺序和数量另算。原来这里为每张卡拼一个 String 再 join，
        // 1.5 秒一次的全量轮询光这一项就要分配几百个字符串。
        let mut digest = 0xcbf2_9ce4_8422_2325_u64;
        for card in &self.cards {
            let mut fold = |value: u64| {
                digest ^= value;
                digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
            };
            fold(card.percent.map(u64::from).unwrap_or(u64::MAX));
            fold(u64::from(card.enabled));
            fold(u64::from(card.tray));
            fold(card.art.len() as u64);
            for unit in card.status.encode_utf16() {
                fold(u64::from(unit));
            }
        }
        let signature = (self.sequence, self.cards.len(), digest);
        let changed = signature != self.signature;
        self.signature = signature;
        if force_form || changed {
            self.sync_form(force_form, &state);
        }
    }

    /// 用刚刚取到的那份状态填表单，不再自己重新取一遍。
    /// `refresh_state` 每轮只该向托盘问一次话，问两遍等于把磁盘和注册表各读两遍。
    fn sync_form(&mut self, force: bool, state: &Value) {
        let focus = self.session.focus().unwrap_or("").to_owned();
        if !force && focus == self.loaded_focus {
            return;
        }
        self.loaded_focus = focus.clone();
        let profile = state
            .get("profiles")
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item.get("key").and_then(Value::as_str) == Some(focus.as_str()))
            });
        if let Some(profile) = profile {
            set_edit(
                self.name_edit,
                profile.get("name").and_then(Value::as_str).unwrap_or(""),
            );
            set_edit(
                self.json_edit,
                profile
                    .get("protocol_json")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            self.icon = profile
                .get("icon")
                .and_then(Value::as_str)
                .unwrap_or("device")
                .to_owned();
            self.icon_path = profile
                .get("icon_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            self.enabled = profile
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            self.tray = profile
                .get("show_in_tray")
                .and_then(Value::as_bool)
                .unwrap_or(true);
        } else if force {
            set_edit(self.name_edit, "");
            set_edit(self.json_edit, "");
            self.icon = "device".to_owned();
            self.icon_path.clear();
            self.evidence.clear();
            self.enabled = true;
            self.tray = true;
        }
        // 两个输入框跟着状态走：全局低电量百分比和刷新间隔（秒）。
        set_edit(self.low_edit, &self.low_percent.to_string());
        set_edit(self.interval_edit, &self.interval.to_string());
    }

    fn tick(&mut self) {
        let elapsed = self.shown_at.elapsed().as_secs_f32();
        // 页面淡入 0.20 秒：短一点，切页时更像系统原生的即时响应。
        let appear = (elapsed / 0.20).clamp(0.0, 1.0);
        let appear_changed = (appear - self.appear).abs() > 0.01;
        self.appear = appear;
        // 悬停过渡按真实帧间隔推进，16ms 一帧时约 0.18 秒走完。
        let frame = self.last_tick.elapsed().as_secs_f32().clamp(0.008, 0.05);
        self.last_tick = Instant::now();
        // 新提示出现时记下时间，2 秒后自己消失；同一条提示不重复计时。
        if self.toast != self.toast_seen {
            self.toast_seen = self.toast.clone();
            self.toast_at = Instant::now();
        }
        let mut animating = false;
        // 深浅色切换：整窗配色按 theme_t 渐变过去，收尾时再改标题栏。
        let theme_target = if self.theme_light() { 1.0 } else { 0.0 };
        if theme_target != self.theme_goal {
            self.theme_goal = theme_target;
        }
        let theme_delta = self.theme_goal - self.theme_t;
        if theme_delta.abs() > 0.002 {
            let theme_step = (frame / 0.24).clamp(0.05, 1.0);
            self.theme_t += theme_delta * theme_step.min(1.0);
            animating = true;
        } else if self.theme_t != self.theme_goal {
            self.theme_t = self.theme_goal;
            animating = true;
        }
        let want_dark = self.theme_t < 0.5;
        if self.caption_dark != want_dark && (self.theme_t - self.theme_goal).abs() < 0.002 {
            self.caption_dark = want_dark;
            self.apply_caption();
        }
        if !self.toast.is_empty() && self.toast_at.elapsed() > Duration::from_secs(2) {
            self.toast.clear();
            self.toast_seen.clear();
            animating = true;
        }
        // 侧栏选中胶囊在格与格之间滑过去，开机自启的滑块也在两个位置间滑动。
        let pages = ["devices", "connect", "settings"];
        let page = pages
            .iter()
            .position(|id| *id == self.session.page())
            .unwrap_or(0);
        let target_rail = 14.0 + page as f32 * 84.0;
        let rail_step = (frame / 0.14).clamp(0.06, 1.0);
        let rail_delta = target_rail - self.rail_y;
        if rail_delta.abs() > 0.5 {
            self.rail_y += rail_delta * rail_step.min(1.0);
            animating = true;
        } else if rail_delta != 0.0 {
            self.rail_y = target_rail;
            animating = true;
        }
        let target_knob = if self.autostart == "enabled" {
            1.0
        } else {
            0.0
        };
        let knob_step = (frame / 0.11).clamp(0.06, 1.0);
        let knob_delta = target_knob - self.auto_knob;
        if knob_delta.abs() > 0.01 {
            self.auto_knob += knob_delta * knob_step.min(1.0);
            animating = true;
        } else if knob_delta != 0.0 {
            self.auto_knob = target_knob;
            animating = true;
        }
        if let Some(id) = self.job {
            let value = self.session.call("job", map_one("job", json!(id)));
            if value.get("done").and_then(Value::as_bool) == Some(true) {
                self.finish_job(value.get("result").cloned().unwrap_or(Value::Null));
                self.job = None;
            } else if value.get("ok").and_then(Value::as_bool) == Some(false) {
                self.toast = message_of(&value);
                self.job = None;
            }
        }
        self.ensure_pick();
        // 窗口被托盘收起来时没人看得见：把轮询放慢到 3 秒，定时器放慢到 1 秒，
        // 也不再去 InvalidateRect。这样隐藏时的常驻开销和托盘本身一个量级。
        // SAFETY: hwnd is the studio window; IsWindowVisible only reads its flags.
        let visible = unsafe { IsWindowVisible(self.hwnd) }.as_bool();
        if visible {
            self.seen_visible = Instant::now();
        } else if self.seen_visible.elapsed() > Duration::from_millis(800)
            && self.painter.has_surface()
        {
            // 窗口收起来了：离屏缓冲加绘制目标一共 4.9 MB，没人看的时候没必要占着。
            // 再打开时第一帧会把它们重建回来。
            self.painter.reset();
        }
        let due =
            self.last_poll.elapsed() >= Duration::from_millis(if visible { 1500 } else { 3000 });
        // 动画途中不去读托盘状态：refresh_state 会走会话和磁盘，正好卡在过渡中间
        // 就会掉一帧。等动画停了再读，读到的也是最新值。
        let busy = self.appear < 1.0 || animating || (self.theme_goal - self.theme_t).abs() > 0.002;
        if due && self.job.is_none() && !busy {
            self.last_poll = Instant::now();
            let before = self.signature;
            let page = self.session.page().to_owned();
            self.refresh_state(false);
            if self.signature != before || self.session.page() != page {
                self.invalidate();
            }
        } else if appear_changed || self.job.is_some() {
            self.invalidate();
        }
        // 悬停和按压用缓动过渡：每帧把每个热区的亮度向目标推进，变化时才重绘。
        let step = (frame / 0.11).clamp(0.05, 1.0);
        let mut moving = false;
        // 槽位是按热区下标分配的，超出的部分永远是 0，不必每帧扫 512 个。
        let slots = self.hits.len();
        for (index, value) in self.glow.iter_mut().take(slots).enumerate() {
            let target = if self.hover == Some(index) { 1.0 } else { 0.0 };
            // 已经到位就直接落位。原来 target == *value 时会走退化的减法分支，
            // 亮度永远在 1.0 和 1.0-step 之间来回跳，定时器就再也停不下来。
            let next = if (*value - target).abs() <= 0.001 {
                target
            } else if target > *value {
                (*value + step).min(target)
            } else {
                (*value - step).max(target)
            };
            if next != *value {
                moving = true;
            }
            *value = next;
        }
        if self.press.is_some() {
            if self.pressed_at.elapsed() > Duration::from_millis(90) {
                self.press = None;
            }
            moving = true;
        }
        // 每一拍都要出一帧：只有每拍都重绘，缓动才是连续的，
        // 否则整段过渡只会画出状态变化那一帧。
        if (moving || animating) && visible {
            self.invalidate();
        }
        // 动画期间把帧节拍交给高精度定时器。原来这里靠 1 毫秒的 SetTimer 指望
        // 「Windows 会合并到屏幕刷新率附近」，实测并不会：它稳定停在 15.5 毫秒，
        // 于是动画封顶 64 帧，在 280 赫兹的屏上就是 14/28 毫秒交替的抖动。
        let running = visible && (self.appear < 1.0 || self.job.is_some() || moving || animating);
        let paced = PACER.with(|slot| {
            let guard = slot.borrow();
            let Some(pacer) = guard.as_ref() else {
                return false;
            };
            if running {
                pacer.arm(frame_micros());
            } else {
                pacer.disarm();
            }
            true
        });
        let delay = if !visible {
            1000
        } else if paced {
            // 有空闲节拍器时，系统定时器只负责每 400 毫秒读一次状态。
            400
        } else if running {
            // 没有高精度节拍器时才退回系统定时器的 16 毫秒。
            16
        } else {
            400
        };
        // SAFETY: hwnd is the studio window and the timer id belongs to it.
        unsafe {
            SetTimer(self.hwnd, TIMER_ID, delay, None);
        };
    }

    fn finish_job(&mut self, result: Value) {
        if let Some(devices) = result.get("devices").and_then(Value::as_array) {
            self.candidates = devices
                .iter()
                .map(|item| Candidate {
                    name: item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("未命名")
                        .to_owned(),
                    evidence: item
                        .get("evidence")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    seed: item
                        .get("seed")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    vid: item.get("vid").and_then(Value::as_u64).unwrap_or(0),
                    pid: item.get("pid").and_then(Value::as_u64).unwrap_or(0),
                    interfaces: item.get("interfaces").and_then(Value::as_u64).unwrap_or(0),
                })
                .collect();
            if self
                .pick
                .is_some_and(|index| index >= self.candidates.len())
            {
                self.pick = None;
            }
            // 扫描结果只在添加设备流程里作为提示出现。
            if self.adding {
                self.output = format!("找到 {} 个可接入设备。", self.candidates.len());
                self.toast = self.output.clone();
            }
        } else if let Some(line) = result.get("line").and_then(Value::as_str) {
            let proved = result
                .get("proved")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            self.proved = proved;
            self.output = if proved {
                format!("{line}\n已读到电量，可以保存。")
            } else {
                format!("{line}\n还没读到电量，先不要保存。")
            };
            self.toast = line.to_owned();
        } else {
            self.output =
                serde_json::to_string_pretty(&result).unwrap_or_else(|_| "任务结束。".to_owned());
            self.toast = result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("任务结束。")
                .to_owned();
        }
        set_edit(self.output_edit, &self.output);
        self.invalidate();
    }

    fn invalidate(&self) {
        // SAFETY: hwnd is the studio window. A null rect invalidates the client area.
        let marked = unsafe { InvalidateRect(self.hwnd, None, false) };
        noted_bool(marked, "刷新界面");
        // 状态一变就要立刻安排下一拍。节拍器在空闲时是停着的，如果只靠
        // 400 毫秒的系统定时器唤醒，点击后的第一帧会先画一次静态画面，
        // 然后空等两三百毫秒，等 tick 终于跑起来时淡入早就结束了。
        PACER.with(|slot| {
            if let Some(pacer) = slot.borrow().as_ref() {
                pacer.arm(frame_micros());
            }
        });
    }

    /// 处理需要弹窗的动作。调用它的地方必须已经放开对 APP 的借用：
    /// 对话框会在同一个线程上跑自己的消息循环，重入 wndproc 再借 APP 就会崩。
    fn run_pending(&mut self, pending: Pending) {
        match pending {
            Pending::PickIcon => {
                let value = self.session.call("pick_icon", Map::new());
                if let Some(path) = value.get("path").and_then(Value::as_str) {
                    self.icon_path = path.to_owned();
                    self.icon = "custom".to_owned();
                    self.toast = "已选择图标。".to_owned();
                } else if value.get("ok").and_then(Value::as_bool) != Some(true) {
                    self.toast = message_of(&value);
                }
            }
            Pending::Delete => self.delete_focused(),
            Pending::Open(target) => {
                let value = self.session.call("open", map_one("target", json!(target)));
                self.note(value);
            }
        }
        self.refresh_state(false);
        self.invalidate();
    }

    fn click(&mut self, x: f32, y: f32) {
        let slot = self.hits.iter().rposition(|(rect, _)| rect.contains(x, y));
        let Some((_, hit)) = slot.and_then(|index| self.hits.get(index).cloned()) else {
            return;
        };
        // 记下按下的热区，绘制时压暗，并在很短的时间后恢复。
        self.press = slot;
        self.pressed_at = Instant::now();
        match hit {
            Hit::Page(page) => {
                self.session.set_page(page);
                self.scroll = 0.0;
                self.appear = 0.0;
                self.shown_at = Instant::now();
                // 从侧栏直接点「接入」时不算在添加设备流程里，不自动扫描。
                self.adding = false;
                self.invalidate();
            }
            Hit::Refresh => {
                let value = self.session.call("refresh", Map::new());
                self.note(value);
            }
            Hit::Add => {
                self.session.set_page("connect");
                self.session.set_focus(None);
                self.loaded_focus = "\u{0}".to_owned();
                let state = self.session.state();
                self.sync_form(true, &state);
                self.step = 0;
                self.proved = false;
                self.seed.clear();
                // 候选列表留到点「AI 分析」后再扫，避免步骤 0 就残留上一轮设备。
                self.candidates.clear();
                self.pick = None;
                // 只有从「接入」进来才算在添加设备流程里；扫描在选设备那一步才开始。
                self.adding = true;
                self.last_pick = Instant::now() - Duration::from_secs(3);
            }
            Hit::Open(key) => {
                self.session.set_page("connect");
                self.session.set_focus(Some(key));
                self.loaded_focus = "\u{0}".to_owned();
                let state = self.session.state();
                self.sync_form(true, &state);
                self.adding = false;
            }
            Hit::ChipEnabled(key) => {
                let enabled = self
                    .cards
                    .iter()
                    .find(|card| card.key == key)
                    .map(|card| !card.enabled);
                if let Some(enabled) = enabled {
                    let value = self.session.call(
                        "patch",
                        map_kv(&[("key", json!(key)), ("enabled", json!(enabled))]),
                    );
                    self.note(value);
                }
            }
            Hit::ChipTray(key) => {
                let tray = self
                    .cards
                    .iter()
                    .find(|card| card.key == key)
                    .map(|card| !card.tray);
                if let Some(tray) = tray {
                    let value = self.session.call(
                        "patch",
                        map_kv(&[("key", json!(key)), ("show_in_tray", json!(tray))]),
                    );
                    self.note(value);
                }
            }
            Hit::Theme(mode) => {
                // 标题栏不在这里改：配色还要渐变一会儿，收尾时 tick 会统一上报。
                self.theme_mode = mode.to_owned();
                self.save_cache();
            }
            Hit::Accent(color) => {
                self.accent = color;
                self.save_cache();
            }
            Hit::IntervalApply => {
                let text = edit_text(self.interval_edit);
                let seconds = text.trim().parse::<u32>().unwrap_or(self.interval);
                let value = self
                    .session
                    .call("set_interval", map_one("seconds", json!(seconds)));
                self.note(value);
            }
            Hit::LowApply => {
                let text = edit_text(self.low_edit);
                let percent = text.trim().parse::<u32>().unwrap_or(self.low_percent);
                let value = self
                    .session
                    .call("set_low", map_one("percent", json!(percent)));
                self.note(value);
            }
            Hit::Autostart(enabled) => {
                let value = self
                    .session
                    .call("autostart", map_one("enabled", json!(enabled)));
                self.note(value);
            }
            Hit::OpenTarget(target) => {
                // 打开链接会拉起浏览器，ShellExecute 期间会自己跑消息循环，
                // 和文件对话框一样要等 APP 的借用放开了再做。
                self.pending = Some(Pending::Open(target));
                return;
            }
            Hit::Focus(key) => {
                self.session.set_focus(Some(key));
                self.loaded_focus = "\u{0}".to_owned();
                let state = self.session.state();
                self.sync_form(true, &state);
            }
            Hit::Candidate(index) => {
                if let Some(item) = self.candidates.get(index) {
                    self.pick = Some(index);
                    self.pick_vid = item.vid;
                    self.pick_pid = item.pid;
                    self.toast = format!("已选定 {}", item.name);
                }
            }
            Hit::AcceptPick => self.accept_pick(),
            Hit::Method(ai) => {
                self.ai_flow = ai;
                self.proved = false;
                if ai {
                    self.step = 1;
                    // 扫描时机=点击 AI 分析之后：立刻排一次候选扫描。
                    self.last_pick = Instant::now() - Duration::from_secs(3);
                    self.start_job("candidates");
                } else {
                    self.step = 2;
                }
            }
            Hit::Back => {
                self.proved = false;
                self.step = match self.step {
                    1 => 0,
                    2 => {
                        if self.ai_flow {
                            1
                        } else {
                            0
                        }
                    }
                    3 => 2,
                    _ => 0,
                };
            }
            Hit::Next => match self.step {
                1 => self.accept_pick(),
                2 => {
                    if self.proved {
                        self.step = 3;
                    } else {
                        self.toast = "先试读，读到电量再进入显示。".to_owned();
                    }
                }
                _ => {}
            },
            Hit::Paste => match paste_text(self.hwnd) {
                Some(text) => {
                    let trimmed = text.trim();
                    let slice = match (trimmed.find('{'), trimmed.rfind('}')) {
                        (Some(start), Some(end)) if end > start => &trimmed[start..=end],
                        _ => trimmed,
                    };
                    match serde_json::from_str::<Value>(slice) {
                        Ok(parsed) => {
                            let pretty = serde_json::to_string_pretty(&parsed)
                                .unwrap_or_else(|_| slice.to_owned());
                            set_edit(self.json_edit, &pretty);
                            self.proved = false;
                            self.toast = "已粘贴 JSON。点「读取并试读」开始验证。".to_owned();
                        }
                        Err(_) => {
                            self.toast = "剪贴板里的内容不是合法的协议 JSON。".to_owned();
                        }
                    }
                }
                None => {
                    self.toast = "剪贴板是空的。".to_owned();
                }
            },
            Hit::Job(kind) => self.start_job(kind),
            Hit::Check => {
                let args = self.collect();
                let value = self.session.call("check", args);
                self.note(value);
            }
            Hit::Save => {
                let args = self.collect();
                let value = self.session.call("save", args);
                self.note(value);
            }
            Hit::Delete => {
                // 确认框会自己跑消息循环，不能在 APP 被借用时弹，交给 run_pending。
                self.pending = Some(Pending::Delete);
                return;
            }
            Hit::Prompt => {
                let value = self.session.call("prompt", self.collect());
                if let Some(text) = value.get("text").and_then(Value::as_str) {
                    self.output = text.to_owned();
                    set_edit(self.output_edit, text);
                    self.toast = if copy_text(self.hwnd, text) {
                        "提示词已复制，并放在下方。".to_owned()
                    } else {
                        "提示词已放在下方，复制到剪贴板失败。".to_owned()
                    };
                } else {
                    self.note(value);
                }
            }
            Hit::PickIcon => {
                // 文件对话框是模态的，会重入 wndproc；先记下来，等 APP 借用结束再开。
                self.pending = Some(Pending::PickIcon);
                return;
            }
            Hit::IconKind(kind) => {
                self.icon = kind;
                if self.icon != "custom" {
                    self.icon_path.clear();
                }
            }
            Hit::ToggleForm(field) => match field {
                "enabled" => self.enabled = !self.enabled,
                "tray" => self.tray = !self.tray,
                _ => {}
            },
        }
        self.refresh_state(false);
        self.invalidate();
    }

    fn start_job(&mut self, kind: &str) {
        if self.job.is_some() {
            self.toast = "上一个读取还没结束。".to_owned();
            return;
        }
        let mut args = Map::new();
        args.insert("kind".to_owned(), json!(kind));
        if kind == "test" {
            let collected = self.collect();
            for (key, value) in collected {
                args.insert(key, value);
            }
        }
        if kind == "scan" {
            args.insert("vid".to_owned(), json!(self.pick_vid));
            args.insert("pid".to_owned(), json!(self.pick_pid));
        }
        let value = self.session.call(kind, args);
        if let Some(id) = value.get("job").and_then(Value::as_u64) {
            self.job = Some(id);
            self.toast = "正在读取…".to_owned();
            self.output = self.toast.clone();
            set_edit(self.output_edit, &self.output);
        } else {
            self.note(value);
        }
    }

    fn delete_focused(&mut self) {
        let Some(key) = self.session.focus().map(str::to_owned) else {
            self.toast = "先选中一台设备。".to_owned();
            return;
        };
        let text = wide("删除这台设备？托盘图标会在下一次刷新时去掉。");
        let title = wide("电量托盘");
        // SAFETY: both strings outlive the call. The dialog is owned by this window.
        let answer = unsafe {
            MessageBoxW(
                self.hwnd,
                PCWSTR(text.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_YESNO | MB_ICONQUESTION,
            )
        };
        if answer.0 != 6 {
            return;
        }
        let value = self.session.call("delete", map_one("key", json!(key)));
        self.note(value);
        self.session.set_focus(None);
        self.loaded_focus = "\u{0}".to_owned();
    }

    fn collect(&self) -> Map<String, Value> {
        // 向导里协议框留空时，用选定设备带上的 seed 顶上，保证提示词/试读/保存仍有协议可用；
        // 一旦用户粘贴了 JSON，框非空，就用框里的内容。聚焦编辑表单时 seed 不参与。
        let json_text = edit_text(self.json_edit);
        let json_text = if json_text.is_empty()
            && self.adding
            && self.session.focus().is_none()
            && !self.seed.is_empty()
        {
            self.seed.clone()
        } else {
            json_text
        };
        map_kv(&[
            ("key", json!(self.session.focus().unwrap_or(""))),
            ("name", json!(edit_text(self.name_edit))),
            ("icon", json!(self.icon)),
            ("icon_path", json!(self.icon_path)),
            ("enabled", json!(self.enabled)),
            ("show_in_tray", json!(self.tray)),
            ("low_percent", json!(self.low_percent)),
            ("json", json!(json_text)),
            ("evidence", json!(edit_text(self.evidence_edit))),
            ("expected", json!(edit_text(self.expected_edit))),
            ("driver", json!(edit_text(self.driver_edit))),
        ])
    }

    fn note(&mut self, value: Value) {
        self.toast = message_of(&value);
        if let Some(text) = value.get("text").and_then(Value::as_str) {
            self.output = text.to_owned();
            set_edit(self.output_edit, text);
        } else if !self.toast.is_empty() {
            self.output = self.toast.clone();
            set_edit(self.output_edit, &self.output);
        }
        self.refresh_state(false);
    }

    /// Record focus changes and start the ring animation: a 16ms timer drives repaint frames until the transition ends.
    fn track_focus_ring(&mut self) {
        // SAFETY: GetFocus returns only this thread's focused window handle.
        let focused = unsafe { GetFocus() };
        let cur = if focused.is_invalid() { None } else { Some(focused.0 as isize) };
        if cur == self.ring_focus {
            // First paint with an already-focused box still needs one fade-in.
            if cur.is_some() && self.ring_at.is_none() {
                self.ring_at = Some(Instant::now());
            }
            return;
        }
        if let Some(old) = self.ring_focus {
            // The fading-out old box needs its last rect, looked up from the placement record.
            self.ring_lost = EDIT_BOXES.with(|slot| {
                slot.borrow()
                    .iter()
                    .find(|(handle, _, _)| *handle == old)
                    .map(|(_, rect, _)| (*rect, Instant::now()))
            });
        }
        self.ring_focus = cur;
        self.ring_at = Some(Instant::now());
        // SAFETY: hwnd is this process's studio window; SetTimer with a fresh id is valid.
        noted_bool(BOOL::from(unsafe { SetTimer(self.hwnd, RING_TIMER_ID, 16, None) } != 0), "Start ring animation timer");
    }

    /// Ring animation frame: repaint, and stop the frame timer once the transition settles.
    fn ring_tick(&mut self, hwnd: HWND) {
        self.invalidate();
        let settled = self
            .ring_at
            .map(|start| start.elapsed().as_secs_f32() > 0.25)
            .unwrap_or(true)
            && self
                .ring_lost
                .as_ref()
                .map(|(_, start)| start.elapsed().as_secs_f32() > 0.25)
                .unwrap_or(true);
        if !settled {
            return;
        }
        self.ring_at = None;
        self.ring_lost = None;
        // SAFETY: the timer id belongs to this window; killing a missing timer only fails the result.
        noted_result(unsafe { KillTimer(hwnd, RING_TIMER_ID) }, "Stop ring animation timer");
    }

    fn paint(&mut self, hdc: HDC) {
        // Layout in the window's own client pixels. Dividing by a monitor DPI
        // that the window manager is not using clips the right edge at 125%.
        self.dpi = 96;
        let mut rect = RECT::default();
        // SAFETY: rect is a local and hwnd is the studio window.
        let got = unsafe { GetClientRect(self.hwnd, &mut rect) };
        noted_result(got, "读取客户区");
        let width = (rect.right - rect.left).max(1) as f32;
        let height = (rect.bottom - rect.top).max(1) as f32;
        let bound = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        // Draw into the paint DC. A HWND target would present over the child
        // edits and make them flash on every hover repaint.
        if self.painter.bind(hdc, &bound).is_err() {
            crate::diag!("界面绘制失败");
            return;
        }
        let Some(target) = self.painter.surface() else {
            return;
        };
        self.hits.clear();
        // 悬停亮度按热区下标跨帧保留，绘制时才能读到上一帧推进到的值；
        // 先补到足够长，绘制过程中新推入的热区也有槽位可读。
        if self.glow.len() < 512 {
            self.glow.resize(512, 0.0);
        }
        // SAFETY: BindDC was called for this paint DC, which stays valid until EndPaint.
        unsafe { target.BeginDraw() };
        let palette = self.palette();
        clear(&target, palette.bg);
        // 万一定时器没跑起来（或被系统吞掉），淡入会永远停在 0，整页被盖成空白；
        // 窗口显示超过 0.6 秒就直接按完全淡入画，页面不会卡在空白状态。
        let stuck = self.appear <= 0.0 && self.shown_at.elapsed().as_secs_f32() > 0.6;
        let fade = if stuck { 1.0 } else { smoothstep(self.appear) };
        paint_rail(&target, self, &palette, height);
        paint_page(&target, self, &palette, width, height, fade);
        // 输入框无边框：聚焦时用主题色圆环描在框外，和圆角角部对齐。
        self.track_focus_ring();
        draw_focus_rings(&target, &palette, self);
        // 页面切换时把内容淡入：先按淡入系数把内容上移，再盖一层渐隐的背景色。
        // 只盖正文区、最多盖到 0.9：页首立刻可见，淡入也更快；
        // 即使哪一帧 appear 没推进，也不会把整页盖成只剩侧栏的空白。
        if fade < 1.0 {
            let cover = ((1.0 - fade) * 0.75).clamp(0.0, 0.75);
            let body = Rect {
                x: RAIL,
                y: 100.0,
                w: width - RAIL,
                h: (height - 100.0).max(0.0),
            };
            fill_alpha(&target, body, 0.0, palette.bg, cover);
        }
        // 热区在绘制时重建：按矩形把悬停亮度搬回同一个控件，再用最近的鼠标位置重新判定悬停，
        // 这样状态轮询或滚动导致热区下标变化时，鼠标下的控件不会闪回未悬停的样子。
        // 稳态下热区每帧都一样，只是悬停亮度在动。先在原地比一遍矩形，
        // 布局没变就直接跳过——省掉每帧两次 Vec 分配和一次 O(n^2) 匹配。
        let shifted = self.hits.len() != self.glow_rects.len()
            || self
                .hits
                .iter()
                .zip(self.glow_rects.iter())
                .any(|((rect, _), other)| rect != other);
        if shifted {
            if self.hits.len() == self.glow_rects.len() {
                for (index, (rect, _)) in self.hits.iter().enumerate() {
                    if self.glow_rects[index] == *rect {
                        continue;
                    }
                    // 位置变了：先按原矩形回头找一次，找不到才归零，
                    // 这样控件重排时悬停亮度不会整片闪一下。
                    let carried = self
                        .glow_rects
                        .iter()
                        .position(|other| other == rect)
                        .and_then(|old| self.glow.get(old).copied())
                        .unwrap_or(0.0);
                    self.glow[index] = carried;
                    self.glow_rects[index] = *rect;
                }
            } else {
                let rects: Vec<Rect> = self.hits.iter().map(|(rect, _)| *rect).collect();
                let mut moved = vec![0.0_f32; rects.len()];
                for (index, rect) in rects.iter().enumerate() {
                    if let Some(old) = self.glow_rects.iter().position(|other| other == rect) {
                        moved[index] = self.glow.get(old).copied().unwrap_or(0.0);
                    }
                }
                self.glow = moved;
                self.glow_rects = rects;
            }
        }
        let next = self
            .hits
            .iter()
            .rposition(|(rect, _)| rect.contains(self.mouse.0, self.mouse.1));
        if next != self.hover {
            self.hover = next;
            self.invalidate();
        }
        // SAFETY: ends the draw started above. A lost device drops the target.
        if unsafe { target.EndDraw(None, None) }.is_err() {
            self.painter.reset();
        } else {
            self.painter.blit(hdc, &bound);
        }
        self.place_edits(width, height);
        self.recolor_edits();
    }

    fn place_edits(&mut self, width: f32, height: f32) {
        // 每帧给 8 个输入框各查一遍窗口矩形是 32 次系统调用；布局没变时
        // 状态里存的就是上一次算出来的结果，直接跳过。
        // 开屏时编辑框和标签一起从下方滑上来，和整页的 appear 动画同步。
        // 这个位移必须在缓存键里，否则动画中途算出的位置会被一直用下去，
        // 输入框文字就会比标签低一截。
        let rise = (1.0 - smoothstep(self.appear)) * 14.0;
        let key = (
            self.session.page().to_owned(),
            self.session.focus().map(str::to_owned),
            self.step,
            self.ai_flow,
            width.round() as i32,
            height.round() as i32,
            self.scroll.round() as i32,
            self.icons.len(),
            (rise * 4.0).round() as i32,
        );
        if self.layout_key == key {
            return;
        }
        self.layout_key = key;
        let connect = self.session.page() == "connect";
        let settings = self.session.page() == "settings";
        let focused = self.session.focus().is_some();
        let show_name = connect && (focused || self.step == 3);
        let show_json = connect && (focused || self.step == 2);
        let field_x = (width - 188.0).max(RAIL + 28.0);
        let (left, top, _bottom) = wizard_geom(width, height, rise);
        // 向导内容列：编辑框右缘贴 col_right，和标签/按钮同列，不撑到卡片边缘。
        let col_w = col_width(width);
        let col_right = left + col_w;
        // 这些坐标必须和 paint_connect / paint_settings 里画标签的位置一致。
        // 设备表单整栏会滚动，编辑框跟着栏位走；滚到页首底下就先藏起来。
        let column = 108.0 - self.scroll + rise;
        // 向导显示页的名称行在步进器下方（与 paint_connect 的标签同排）；聚焦表单仍在栏内。
        let name_y = if focused { column + 10.0 } else { 232.0 + rise };
        let name_x = if focused { 372.0 } else { left + 64.0 };
        let json_y = if focused {
            column + 76.0
        } else if self.ai_flow && self.step == 2 {
            top + 176.0
        } else {
            top + 32.0
        };
        // 向导里协议框一直撑到按钮行上方；聚焦表单维持固定 160 高。
        let json_h = if focused {
            160.0
        } else {
            (height - 132.0 - json_y).max(80.0)
        };
        // Only check the top edge: the bottom is clipped naturally by the window's client area; checking the bottom edge would make the whole box disappear early.
        let in_view = |top: f32| top >= 104.0;
        let show_name_row = show_name && in_view(name_y);
        let show_json_row = show_json && in_view(json_y);
        place(
            self.name_edit,
            self.dpi,
            name_x,
            name_y,
            if focused {
                field_width(name_x, width)
            } else {
                (col_right - name_x).max(80.0)
            },
            30.0,
            show_name_row,
        );
        // 聚焦表单的编辑框统一对齐 372（与名称框同列），不随向导列左缘漂移。
        let json_x = if focused { 372.0 } else { left };
        place(
            self.json_edit,
            self.dpi,
            json_x,
            json_y,
            if focused {
                field_width(json_x, width)
            } else {
                col_w
            },
            json_h,
            show_json_row,
        );
        let show_output = connect && focused;
        // 标签画在 530 这一行，编辑框要再让 26 像素，否则框会把标签盖住。
        let output_y = if focused {
            column + 556.0 + icon_row_extra(&self.icons, 320.0, width - 28.0)
        } else {
            height - 152.0 + rise
        };
        place(
            self.output_edit,
            self.dpi,
            320.0,
            output_y,
            field_width(320.0, width),
            92.0,
            show_output && in_view(output_y),
        );
        // 设置页两行的「应用」按钮分别在 112 + 314 和 112 + 386 处，
        // 输入框和按钮同高同排，放在按钮左边留 12 像素间距。
        // 子编辑框是独立窗口，盖不过页首的底色，滚到标题底下时要自己藏起来，
        // 否则会和标题叠在一起。
        let interval_y = 426.0 - self.scroll + rise;
        let low_y = 498.0 - self.scroll + rise;
        let interval_show = settings && in_view(interval_y);
        let low_show = settings && in_view(low_y);
        place(
            self.interval_edit,
            self.dpi,
            field_x,
            interval_y,
            76.0,
            34.0,
            interval_show,
        );
        place(
            self.low_edit,
            self.dpi,
            field_x,
            low_y,
            76.0,
            34.0,
            low_show,
        );
        let show_meta = connect && !focused && self.step == 2 && self.ai_flow;
        place(
            self.evidence_edit,
            self.dpi,
            left + 52.0,
            top,
            (col_right - (left + 52.0)).max(80.0),
            52.0,
            show_meta,
        );
        place(
            self.expected_edit,
            self.dpi,
            left + 84.0,
            top + 72.0,
            92.0,
            28.0,
            show_meta,
        );
        place(
            self.driver_edit,
            self.dpi,
            left + 256.0,
            top + 72.0,
            (col_right - (left + 256.0)).max(80.0),
            28.0,
            show_meta,
        );
    }

    fn ensure_pick(&mut self) {
        if !self.adding
            || self.session.page() != "connect"
            || self.session.focus().is_some()
            || self.step != 1
            || !self.ai_flow
            || self.job.is_some()
        {
            return;
        }
        if self.last_pick.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_pick = Instant::now();
        self.start_job("candidates");
    }

    fn accept_pick(&mut self) {
        let Some(index) = self.pick else {
            self.toast = "先在列表里选一台设备。".to_owned();
            return;
        };
        let Some(item) = self.candidates.get(index).cloned() else {
            self.toast = "这台设备已经不在列表里。".to_owned();
            self.pick = None;
            return;
        };
        set_edit(self.name_edit, &item.name);
        // seed 存起来给提示词/试读/保存用，但协议框留空，让用户自己粘贴 AI 结果。
        self.seed = item.seed.clone();
        set_edit(self.json_edit, "");
        set_edit(self.evidence_edit, &item.evidence);
        self.evidence = item.evidence;
        self.pick_vid = item.vid;
        self.pick_pid = item.pid;
        self.session.set_focus(None);
        self.proved = false;
        self.step = 2;
        self.toast = "已带上这台设备的证据。可以复制提示词，或直接粘贴 JSON。".to_owned();
    }

    fn recolor_edits(&mut self) {
        let palette = self.palette();
        // 编辑框底色要和面板拉开才看得清：浅色把 control 往 line 压深三成，
        // 深色往 text 提亮一点；两个主题的输入区都明显区别于卡片。
        let color = if palette.dark {
            mix(palette.control, palette.text, 0.08)
        } else {
            mix(palette.control, palette.line, 0.3)
        };
        let same = self.edit_color == color && !self.edit_brush.is_invalid();
        let brush = if same {
            self.edit_brush
        } else {
            // SAFETY: the color is a local. The old brush is deleted only after the new one is stored.
            let brush = unsafe { CreateSolidBrush(COLORREF(colorref(color))) };
            if brush.is_invalid() {
                crate::diag!("创建编辑框画刷失败");
                return;
            }
            brush
        };
        let old = self.edit_brush;
        self.edit_brush = brush;
        self.edit_color = color;
        // 先把画刷公布到只读副本里，再让子编辑框重绘。子编辑框重绘时会同步发来
        // WM_CTLCOLOREDIT，那时 APP 正被可变借用，只能读这份副本。
        EDIT_LOOK.with(|slot| {
            *slot.borrow_mut() = EditLook {
                brush,
                text: COLORREF(colorref(palette.text)),
                back: COLORREF(colorref(color)),
            };
        });
        if same {
            return;
        }
        for hwnd in [
            self.name_edit,
            self.json_edit,
            self.low_edit,
            self.output_edit,
            self.evidence_edit,
            self.expected_edit,
            self.driver_edit,
        ] {
            if hwnd.is_invalid() {
                continue;
            }
            // SAFETY: these are child edits of the studio window.
            let redrawn = unsafe { InvalidateRect(hwnd, None, true) };
            noted_bool(redrawn, "重绘编辑框");
        }
        if !old.is_invalid() {
            // SAFETY: the edits will select the new brush on the next color message.
            let deleted = unsafe { DeleteObject(HGDIOBJ(old.0)) };
            if !deleted.as_bool() {
                crate::diag!("释放编辑框画刷失败");
            }
        }
    }
}

impl Painter {
    fn open() -> Result<Self> {
        // SAFETY: no options pointer; the factories are reference-counted.
        let factory: ID2D1Factory = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|error| BatteryTrayError::Gui(error.to_string()))?
        };
        // SAFETY: no options pointer; the factory is reference-counted.
        let write: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|error| BatteryTrayError::Gui(error.to_string()))?
        };
        Ok(Self {
            title: text_format(&write, 36.0, true, false)?,
            body: text_format(&write, 18.0, false, false)?,
            small: text_format(&write, 16.0, false, false)?,
            percent: text_format(&write, 38.0, true, true)?,
            button: text_format(&write, 17.0, true, true)?,
            center: text_format(&write, 17.0, false, true)?,
            small_center: text_format(&write, 15.0, false, true)?,
            factory,
            _write: write,
            target: None,
            render: None,
            last_dc: None,
            last_rect: None,
            mem: None,
            glyphs: HashMap::new(),
        })
    }

    fn bind(&mut self, hdc: HDC, rect: &RECT) -> Result<()> {
        if self.target.is_none() {
            let render = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: windows::Win32::Graphics::Direct2D::Common::D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            // SAFETY: render outlives the call; the factory is reference-counted.
            let target = unsafe {
                self.factory
                    .CreateDCRenderTarget(&render)
                    .map_err(|error| BatteryTrayError::Gui(error.to_string()))?
            };
            if let Ok(surface) = target.cast::<ID2D1RenderTarget>() {
                // SAFETY: grayscale avoids ClearType fringes on the dark background.
                unsafe { surface.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
            }
            self.target = Some(target);
            self.glyphs.clear();
            // 旧目标的画刷不能给新目标用，一起丢掉。
            drop_brushes();
            self.render = None;
            self.last_dc = None;
            self.last_rect = None;
        }
        let Some(target) = self.target.clone() else {
            return Err(BatteryTrayError::Gui("没有绘制目标".to_owned()));
        };
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return Err(BatteryTrayError::Gui("客户区尺寸无效".to_owned()));
        }
        if self.mem.as_ref().map(MemSurface::size) != Some((width, height)) {
            self.mem = MemSurface::create(width, height);
            self.last_dc = None;
            self.last_rect = None;
        }
        let Some(mem_dc) = self.mem.as_ref().map(|mem| mem.dc) else {
            return Err(BatteryTrayError::Gui("没有离屏缓冲".to_owned()));
        };
        let _ = hdc;
        // 同一个 DC、同一块矩形：直接沿用上次的绑定。离屏 DC 尺寸不变时
        // 重复 BindDC 只会让 D2D 重建内部表面。
        let same = self.last_dc == Some(mem_dc)
            && self
                .last_rect
                .map(|last| {
                    last.left == rect.left
                        && last.top == rect.top
                        && last.right == rect.right
                        && last.bottom == rect.bottom
                })
                .unwrap_or(false);
        if same && self.render.is_some() {
            return Ok(());
        }
        // SAFETY: mem_dc outlives the render target and only D2D writes through it.
        unsafe { target.BindDC(mem_dc, rect) }
            .map_err(|error| BatteryTrayError::Gui(error.to_string()))?;
        if self.render.is_none() {
            if let Ok(render) = target.cast::<ID2D1RenderTarget>() {
                self.render = Some(render);
            }
        }
        self.last_dc = Some(mem_dc);
        self.last_rect = Some(*rect);
        Ok(())
    }

    /// 把离屏缓冲拷到窗口 DC。只拷这一帧真正画过的那块。
    fn blit(&self, hdc: HDC, rect: &RECT) {
        let Some(mem) = self.mem.as_ref() else {
            return;
        };
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return;
        }
        // SAFETY: both DCs are alive; the source is our own DIB of at least this size.
        let copied = unsafe {
            BitBlt(
                hdc, rect.left, rect.top, width, height, mem.dc, rect.left, rect.top, SRCCOPY,
            )
        };
        if copied.is_err() {
            crate::diag!("离屏缓冲拷贝失败");
        }
    }

    /// 还留着离屏缓冲吗。窗口藏起来之后要靠它判断值不值得释放。
    fn has_surface(&self) -> bool {
        self.target.is_some()
    }

    /// 丢掉绘制目标。设备丢失或窗口重建后必须重新创建，
    /// 缓存的转换结果与绑定信息也一起作废。
    fn reset(&mut self) {
        self.target = None;
        self.render = None;
        self.last_dc = None;
        self.last_rect = None;
        self.mem = None;
        self.glyphs.clear();
        // 画刷挂在旧目标上，一起丢掉。
        drop_brushes();
    }

    fn surface(&self) -> Option<ID2D1RenderTarget> {
        if let Some(render) = self.render.clone() {
            return Some(render);
        }
        self.target.as_ref().and_then(|target| target.cast().ok())
    }
}

fn paint_rail(target: &ID2D1RenderTarget, app: &mut App, palette: &Palette, height: f32) {
    fill(
        target,
        Rect {
            x: 0.0,
            y: 0.0,
            w: RAIL,
            h: height,
        },
        0.0,
        palette.rail,
    );
    // 导航栏与内容区之间用一条 1 像素的细线分开。
    fill(
        target,
        Rect {
            x: RAIL - 1.0,
            y: 0.0,
            w: 1.0,
            h: height,
        },
        0.0,
        palette.line,
    );
    let pages = [
        ("devices", "设备"),
        ("connect", "接入"),
        ("settings", "设置"),
    ];
    // 悬停淡亮必须先画。胶囊滑动时会经过中间的格子，如果悬停底色后画，
    // 就会正好盖住正在移动的那一块，看起来像胶囊被白框打断。
    for (index, (id, _)) in pages.iter().enumerate() {
        let on = app.session.page() == *id;
        let glow = app.glow.get(index).copied().unwrap_or(0.0);
        if !on && glow > 0.004 {
            let rect = Rect {
                x: 12.0,
                y: 14.0 + index as f32 * 84.0,
                w: RAIL - 24.0,
                h: 74.0,
            };
            fill(
                target,
                rect,
                8.0,
                mix(palette.rail, palette.card_hover, glow),
            );
        }
    }
    // 选中胶囊是一个整体，切页时从上一格滑到下一格，而不是硬生生跳过去。
    let pill = Rect {
        x: 12.0,
        y: app.rail_y,
        w: RAIL - 24.0,
        h: 74.0,
    };
    fill(target, pill, 8.0, mix(palette.rail, palette.accent, 0.16));
    fill(
        target,
        Rect {
            x: pill.x,
            y: pill.y + 18.0,
            w: 3.0,
            h: pill.h - 36.0,
        },
        1.5,
        palette.accent,
    );
    for (index, (id, label)) in pages.iter().enumerate() {
        let rect = Rect {
            x: 12.0,
            y: 14.0 + index as f32 * 84.0,
            w: RAIL - 24.0,
            h: 74.0,
        };
        let on = app.session.page() == *id;
        let glow = app.glow.get(index).copied().unwrap_or(0.0);
        let ink = if on {
            palette.text
        } else {
            mix(palette.muted, palette.text, glow * 0.6)
        };
        let hole = if on {
            mix(palette.rail, palette.accent, 0.16)
        } else {
            mix(palette.rail, palette.card_hover, glow)
        };
        paint_mark(
            target,
            id,
            rect.x + rect.w / 2.0,
            rect.y + 12.0,
            if on { palette.accent } else { ink },
            hole,
        );
        draw(
            target,
            &app.painter.center,
            label,
            Rect {
                x: rect.x,
                y: rect.y + 36.0,
                w: rect.w,
                h: 30.0,
            },
            ink,
        );
        app.hits.push((rect, Hit::Page(id)));
    }
}

fn paint_page(
    target: &ID2D1RenderTarget,
    app: &mut App,
    palette: &Palette,
    width: f32,
    height: f32,
    fade: f32,
) {
    // 切换页面时内容先下沉再升回原位，配合 paint 里的淡入遮罩。
    let rise = (1.0 - fade) * 14.0;
    match app.session.page() {
        "settings" => paint_settings(target, app, palette, width, height, rise),
        "connect" => paint_connect(target, app, palette, width, height, rise),
        _ => paint_devices(target, app, palette, width, height, rise),
    }
    if !app.toast.is_empty() {
        // 提示改成底部药丸：淡入、停两秒、再淡出，不再是一行容易错过的灰字。
        let age = app.toast_at.elapsed().as_secs_f32();
        let enter = (age / 0.12).clamp(0.0, 1.0);
        let leave = ((2.0 - age) / 0.22).clamp(0.0, 1.0);
        let alpha = enter.min(leave);
        if alpha > 0.01 {
            let text_w = app.toast.chars().count() as f32 * 16.5;
            let pill_w = (text_w + 48.0).clamp(140.0, (width - RAIL - 56.0).max(140.0));
            let rect = Rect {
                x: RAIL + 28.0,
                y: height - 54.0 + (1.0 - alpha) * 8.0,
                w: pill_w,
                h: 36.0,
            };
            fill_alpha(
                target,
                rect,
                18.0,
                mix(palette.card, palette.bg, 0.35),
                alpha * 0.97,
            );
            fill_alpha(
                target,
                Rect {
                    x: rect.x,
                    y: rect.y + 22.0,
                    w: 3.0,
                    h: 8.0,
                },
                1.5,
                palette.accent,
                alpha,
            );
            draw_alpha(
                target,
                &app.painter.small,
                &app.toast,
                Rect {
                    x: rect.x + 24.0,
                    y: rect.y,
                    w: pill_w - 40.0,
                    h: 36.0,
                },
                palette.text,
                alpha,
            );
        }
    }
}

fn paint_devices(
    target: &ID2D1RenderTarget,
    app: &mut App,
    palette: &Palette,
    width: f32,
    height: f32,
    rise: f32,
) {
    let gap = 16.0;
    let inner = width - RAIL - 56.0;
    // 窄窗口放两列会把设备名挤成一字一行，宁可收成一列。
    let cols: usize = if inner >= 2.0 * 300.0 + gap { 2 } else { 1 };
    let card_w = ((inner - gap * (cols as f32 - 1.0)) / cols as f32).max(240.0);
    let card_h = if app.cards.iter().any(|card| !card.art.is_empty()) {
        340.0
    } else {
        148.0
    };
    let rows = app.cards.len().div_ceil(cols) as f32;
    // 卡片多到超出一屏时允许滚：滚到底正好看见最后一行。
    app.max_scroll = (118.0 + rows * (card_h + gap) - gap + 24.0 - height).max(0.0);
    if app.cards.is_empty() {
        draw(
            target,
            &app.painter.body,
            "还没有设备。",
            Rect {
                x: RAIL + 28.0,
                y: 140.0,
                w: 300.0,
                h: 30.0,
            },
            palette.text,
        );
        button(
            target,
            app,
            Rect {
                x: RAIL + 28.0,
                y: 180.0,
                w: 128.0,
                h: 38.0,
            },
            "接入一台",
            true,
            palette,
            Hit::Add,
        );
    }
    // 取走再放回：既不用每帧克隆整份设备列表，又能继续把 &mut App 传给
    // chip()/draw_art()。循环结束后立刻归还，页首要读它。
    let cards = std::mem::take(&mut app.cards);
    for (index, card) in cards.iter().enumerate() {
        let col = index % cols;
        let row = index / cols;
        // 卡片依次入场，相邻两张隔 40ms，比整页一起滑上来更有层次。
        let stagger = ((rise / 14.0) - index as f32 * 0.10).clamp(0.0, 1.0);
        let rect = Rect {
            x: RAIL + 28.0 + col as f32 * (card_w + gap),
            y: 118.0 + row as f32 * (card_h + gap) - app.scroll + stagger * 14.0,
            w: card_w,
            h: card_h,
        };
        if rect.y + rect.h < 112.0 || rect.y > height {
            continue;
        }
        // 卡片自己的热区排在启用/托盘两个开关之后，用它的缓动值做悬停过渡。
        let open_slot = app.hits.len() + 2;
        let glow = app.glow.get(open_slot).copied().unwrap_or(0.0);
        let art = !card.art.is_empty();
        fill(
            target,
            rect,
            CARD_RADIUS,
            mix(
                palette.card,
                palette.card_hover,
                if art { 0.0 } else { glow },
            ),
        );
        // 浅色下卡片靠一条细边成形，深色下靠亮度差；悬停时边线渐变成强调色。
        stroke(
            target,
            rect,
            CARD_RADIUS,
            mix(palette.line, palette.accent, glow),
        );
        let text_y = if art {
            rect.y + rect.h - 92.0
        } else {
            rect.y + 16.0
        };
        if art {
            let portrait = Rect {
                x: rect.x + 28.0,
                y: rect.y + 10.0,
                w: rect.w - 56.0,
                h: rect.h - 132.0,
            };
            draw_art(target, &mut app.painter, &card.art, portrait, app.dpi);
            // 图标落地处垫一层半透明投影：几层同心椭圆从外到内叠出不透明度，
            // 边缘自然虚化，图标看起来是放在卡片上而不是浮在空白里。
            shadow(
                target,
                rect.x + rect.w * 0.5,
                portrait.y + portrait.h - 2.0,
                portrait.w * 0.34,
                11.0,
                palette,
            );
        } else {
            let well = Rect {
                x: rect.x + 16.0,
                y: rect.y + 18.0,
                w: 46.0,
                h: 46.0,
            };
            fill(target, well, 10.0, mix(palette.card, palette.accent, 0.16));
            paint_mark(
                target,
                &card.icon,
                well.x + 23.0,
                well.y + 12.0,
                palette.accent,
                mix(palette.card, palette.accent, 0.16),
            );
        }
        let text_x = if art { rect.x + 16.0 } else { rect.x + 70.0 };
        draw(
            target,
            &app.painter.body,
            &card.name,
            Rect {
                x: text_x,
                y: text_y,
                w: rect.w - 190.0,
                h: 30.0,
            },
            palette.text,
        );
        let percent = card
            .percent
            .map(|value| format!("{value}%"))
            .unwrap_or_else(|| "—".to_owned());
        let percent_color = level_color(card, palette);
        draw(
            target,
            &app.painter.percent,
            &percent,
            Rect {
                x: rect.x + rect.w - 120.0,
                y: text_y,
                w: 104.0,
                h: 46.0,
            },
            if card.percent.is_some() {
                palette.text
            } else {
                palette.muted
            },
        );
        let track = Rect {
            x: rect.x + rect.w - 108.0,
            y: text_y + 50.0,
            w: 88.0,
            h: 4.0,
        };
        fill(target, track, 2.0, palette.line);
        let width_fill = track.w * f32::from(card.percent.unwrap_or(0)) / 100.0;
        if width_fill > 0.0 {
            fill(
                target,
                Rect {
                    x: track.x,
                    y: track.y,
                    w: width_fill,
                    h: track.h,
                },
                2.0,
                percent_color,
            );
        }
        let chip_y = if art {
            rect.y + rect.h - 44.0
        } else {
            rect.y + 92.0
        };
        let enable = Rect {
            x: rect.x + 16.0,
            y: chip_y,
            w: 72.0,
            h: 32.0,
        };
        let tray = Rect {
            x: rect.x + 96.0,
            y: chip_y,
            w: 72.0,
            h: 32.0,
        };
        chip(
            target,
            app,
            enable,
            "启用",
            card.enabled,
            palette,
            Hit::ChipEnabled(card.key.clone()),
        );
        chip(
            target,
            app,
            tray,
            "托盘",
            card.tray,
            palette,
            Hit::ChipTray(card.key.clone()),
        );
        let open_h = (chip_y - 4.0 - rect.y).max(40.0);
        app.hits.push((
            Rect {
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: open_h,
            },
            Hit::Open(card.key.clone()),
        ));
    }
    app.cards = cards;
    // 页首最后画：卡片向上滚动时从页首底下穿过去，标题不会被盖住。
    fill(
        target,
        Rect {
            x: RAIL + 1.0,
            y: 0.0,
            w: width - RAIL - 1.0,
            h: 112.0 + rise,
        },
        0.0,
        palette.bg,
    );
    draw(
        target,
        &app.painter.title,
        "设备",
        Rect {
            x: RAIL + 28.0,
            y: 16.0 + rise,
            w: 260.0,
            h: 48.0,
        },
        palette.text,
    );
    let sub = summary_line(app);
    draw(
        target,
        &app.painter.small,
        &sub,
        Rect {
            x: RAIL + 28.0,
            y: 64.0 + rise,
            w: 460.0,
            h: 26.0,
        },
        palette.muted,
    );
    // 页首两个按钮放大一档，和标题同高，点起来更稳。
    let refresh = Rect {
        x: width - 236.0,
        y: 22.0 + rise,
        w: 88.0,
        h: 40.0,
    };
    let add = Rect {
        x: width - 136.0,
        y: 22.0 + rise,
        w: 104.0,
        h: 40.0,
    };
    button(target, app, refresh, "刷新", false, palette, Hit::Refresh);
    button(target, app, add, "接入", true, palette, Hit::Add);
}

fn paint_settings(
    target: &ID2D1RenderTarget,
    app: &mut App,
    palette: &Palette,
    width: f32,
    height: f32,
    rise: f32,
) {
    // 正文先画，最后用一条底色把页首盖回去再画标题：滚上去的内容不会和标题叠在一起。
    let top = 112.0 - app.scroll + rise;
    let left = RAIL + 28.0;
    row(
        target,
        app,
        palette,
        top,
        "外观",
        "跟随系统，或固定深色、浅色。",
    );
    let modes = [("system", "跟随系统"), ("dark", "深色"), ("light", "浅色")];
    for (index, (id, label)) in modes.iter().enumerate() {
        let rect = Rect {
            x: left + index as f32 * 126.0,
            y: top + 62.0,
            w: 116.0,
            h: 38.0,
        };
        chip(
            target,
            app,
            rect,
            label,
            app.theme_mode == *id,
            palette,
            Hit::Theme(id),
        );
    }
    row(
        target,
        app,
        palette,
        top + 126.0,
        "主题色",
        "默认绿色。不写入设备配置。",
    );
    let presets = [
        ([0x2f, 0x9e, 0x5b], "绿"),
        ([0x3b, 0x82, 0xf6], "蓝"),
        ([0xe6, 0xa1, 0x5c], "琥珀"),
    ];
    for (index, (color, label)) in presets.iter().enumerate() {
        let rect = Rect {
            x: left + index as f32 * 100.0,
            y: top + 188.0,
            w: 90.0,
            h: 38.0,
        };
        chip(
            target,
            app,
            rect,
            label,
            app.accent == *color,
            palette,
            Hit::Accent(*color),
        );
    }
    // 刷新间隔改成自己填秒数：输入框和「应用」按钮同一排。
    row(
        target,
        app,
        palette,
        top + 252.0,
        "刷新间隔",
        "自己填秒数，30 到 1800 之间。托盘按它读设备。",
    );
    button(
        target,
        app,
        Rect {
            x: width - 100.0,
            y: top + 314.0,
            w: 72.0,
            h: 34.0,
        },
        "应用",
        false,
        palette,
        Hit::IntervalApply,
    );
    row(
        target,
        app,
        palette,
        top + 378.0,
        "全局低电量",
        "仍写入配置。托盘提醒用的是每台设备自己的阈值。",
    );
    button(
        target,
        app,
        Rect {
            x: width - 100.0,
            y: top + 386.0,
            w: 72.0,
            h: 34.0,
        },
        "应用",
        true,
        palette,
        Hit::LowApply,
    );
    row(
        target,
        app,
        palette,
        top + 450.0,
        "开机自启",
        &autostart_hint(&app.autostart),
    );
    pill_switch(
        target,
        app,
        palette,
        Rect {
            x: width - 84.0,
            y: top + 452.0,
            w: 56.0,
            h: 30.0,
        },
    );
    // 关于只留版本号和两个按钮，说明文字不再占版面。
    row(
        target,
        app,
        palette,
        top + 522.0,
        &format!("关于 {}", app.version),
        "",
    );
    button(
        target,
        app,
        Rect {
            x: left,
            y: top + 556.0,
            w: 140.0,
            h: 36.0,
        },
        "打开项目主页",
        false,
        palette,
        Hit::OpenTarget("project"),
    );
    button(
        target,
        app,
        Rect {
            x: left + 152.0,
            y: top + 556.0,
            w: 116.0,
            h: 36.0,
        },
        "打开日志",
        false,
        palette,
        Hit::OpenTarget("log"),
    );
    // 可滚范围：最后一行落在 112 + 592，下面留 24 像素。
    app.max_scroll = (112.0 + 592.0 + 24.0 - height).max(0.0);
    // 页首最后盖回来再画标题，滚上去的内容不会和标题叠在一起。
    fill(
        target,
        Rect {
            x: RAIL + 1.0,
            y: 0.0,
            w: width - RAIL - 1.0,
            h: 100.0 + rise,
        },
        0.0,
        palette.bg,
    );
    // Diffuse shadow under the page header so the title area and scrolling content don't stick together.
    diffuse_shadow(
        target,
        Rect {
            x: RAIL + 1.0,
            y: 100.0 + rise,
            w: width - RAIL - 1.0,
            h: 24.0,
        },
        palette,
    );
    draw(
        target,
        &app.painter.title,
        "设置",
        Rect {
            x: left,
            y: 16.0 + rise,
            w: 220.0,
            h: 48.0,
        },
        palette.text,
    );
    draw(
        target,
        &app.painter.small,
        "外观、间隔、自启和关于。主题只保存在这台电脑上。",
        Rect {
            x: left,
            y: 64.0 + rise,
            w: width - RAIL - 56.0,
            h: 26.0,
        },
        palette.muted,
    );
}

fn paint_connect(
    target: &ID2D1RenderTarget,
    app: &mut App,
    palette: &Palette,
    width: f32,
    height: f32,
    rise: f32,
) {
    let focused = app.session.focus().is_some();
    app.max_scroll = 0.0;
    let title = "接入";
    let sub = if focused {
        "改名称、图标和协议。协议有改动时，要先试读到电量才能保存。"
    } else {
        match app.step {
            0 => "先选择一种导入方式。两种方式都会验证设备是否真的能读出电量。",
            1 => "列表每 2 秒自动刷新，可以插拔设备确认；选中后点「下一步」。",
            2 => {
                if app.ai_flow {
                    "复制提示词交给 AI，或直接粘贴协议 JSON；试读到电量后才能进入下一步。"
                } else {
                    "粘贴协议 JSON 后点「读取并试读」；读到电量后才能进入下一步。"
                }
            }
            _ => "改好名称和图标再保存。协议已经通过实机试读验证。",
        }
    };
    draw(
        target,
        &app.painter.title,
        title,
        Rect {
            x: RAIL + 28.0,
            y: 16.0 + rise,
            w: 220.0,
            h: 48.0,
        },
        palette.text,
    );
    draw(
        target,
        &app.painter.small,
        sub,
        Rect {
            x: RAIL + 28.0,
            y: 64.0 + rise,
            w: (width - RAIL - 56.0).max(180.0),
            h: 26.0,
        },
        palette.muted,
    );
    // 内容列可用宽度：与 wizard_geom 同一套算法（见 col_width）。
    let col_w = col_width(width);
    // 左侧设备列表与右侧表单之间靠间距分区，不再画竖线。
    let mut y = 130.0 + rise;
    button(
        target,
        app,
        Rect {
            x: RAIL + 16.0,
            y,
            w: 192.0,
            h: 36.0,
        },
        "新建设备",
        !focused,
        palette,
        Hit::Add,
    );
    y += 56.0;
    let cards = std::mem::take(&mut app.cards);
    for card in cards.iter() {
        let rect = Rect {
            x: RAIL + 16.0,
            y,
            w: 192.0,
            h: 38.0,
        };
        let on = app.session.focus() == Some(card.key.as_str());
        let slot = app.hits.len();
        let glow = app.glow.get(slot).copied().unwrap_or(0.0);
        let base = if on {
            mix(palette.card, palette.accent, 0.20)
        } else {
            palette.card
        };
        fill(
            target,
            rect,
            6.0,
            mix(base, palette.control_hover, if on { 0.0 } else { glow }),
        );
        if on {
            fill(
                target,
                Rect {
                    x: rect.x,
                    y: rect.y + 10.0,
                    w: 3.0,
                    h: rect.h - 20.0,
                },
                1.5,
                palette.accent,
            );
        } else {
            stroke(target, rect, 6.0, palette.line);
        }
        draw(
            target,
            &app.painter.center,
            &card.name,
            rect,
            if on {
                palette.text
            } else {
                mix(palette.text, palette.muted, 0.0)
            },
        );
        app.hits.push((rect, Hit::Focus(card.key.clone())));
        y += 52.0;
    }
    if focused {
        // 右栏整体按 scroll 上移：窗口矮的时候还能滚到底下的图标和试读输出，
        // 不会像以前那样把图标行压在输出框底下。裁到页首底下，滚上去的部分直接不见。
        let top = 108.0 - app.scroll + rise;
        // 滚出可见区的按钮已经看不见了，热区也要一起丢掉，不然点页首会误触。
        let first_hit = app.hits.len();
        clip_push(
            target,
            Rect {
                x: RAIL + 1.0,
                y: 104.0,
                w: width - RAIL - 1.0,
                h: (height - 104.0).max(0.0),
            },
        );
        draw(
            target,
            &app.painter.small,
            "名称",
            Rect {
                x: 320.0,
                y: top + 10.0,
                w: 56.0,
                h: 30.0,
            },
            palette.muted,
        );
        draw(
            target,
            &app.painter.small,
            "协议 JSON",
            Rect {
                x: 320.0,
                y: top + 48.0,
                w: 130.0,
                h: 26.0,
            },
            palette.muted,
        );
        let actions = [
            (Hit::Check, "检查", false),
            (Hit::Job("test"), "试读", false),
            (Hit::Save, "保存", true),
            (Hit::Delete, "删除", false),
            (Hit::PickIcon, "图标", false),
        ];
        for (index, (hit, label, primary)) in actions.into_iter().enumerate() {
            let rect = Rect {
                x: 320.0 + index as f32 * 100.0,
                y: top + 272.0,
                w: 90.0,
                h: 36.0,
            };
            button(target, app, rect, label, primary, palette, hit);
        }
        let extra = paint_icon_row(target, app, palette, 320.0, top + 340.0, width - 28.0);
        let after = top + 392.0 + extra;
        if app.icon == "custom" && !app.icon_path.is_empty() {
            // 自定义图标在这里给一张预览，选完之后能马上确认是哪张图。
            let path = app.icon_path.clone();
            let card = Rect {
                x: 320.0,
                y: after,
                w: 148.0,
                h: 124.0,
            };
            fill(target, card, CARD_RADIUS, palette.card);
            stroke(target, card, CARD_RADIUS, palette.line);
            draw_art(
                target,
                &mut app.painter,
                &path,
                Rect {
                    x: card.x + 12.0,
                    y: card.y + 10.0,
                    w: card.w - 24.0,
                    h: card.h - 42.0,
                },
                app.dpi,
            );
            draw(
                target,
                &app.painter.small,
                "自定义图标",
                Rect {
                    x: card.x + 12.0,
                    y: card.y + card.h - 26.0,
                    w: card.w - 24.0,
                    h: 20.0,
                },
                palette.muted,
            );
        }
        let output = after + 138.0;
        draw(
            target,
            &app.painter.small,
            "试读输出",
            Rect {
                x: 320.0,
                y: output,
                w: 130.0,
                h: 24.0,
            },
            palette.muted,
        );
        // 内容总高 = 栏首 108 + 输出区 530 + 图标换行额外高度 + 标签 26 + 框高 92 + 底部留白 28。
        // 少算一点会让最后一截滚不出来，多算一点则能滚出大片空白，这里按实际高度给。
        app.max_scroll = (808.0 + extra - height).max(0.0);
        clip_pop(target);
        let tail: Vec<(Rect, Hit)> = app.hits.split_off(first_hit);
        app.hits.extend(
            tail.into_iter()
                .filter(|(rect, _)| rect.y + rect.h > 106.0 && rect.y < height),
        );
    } else {
        // 大容器面板：把进度条与右侧全部内容（方式/选择/协议/显示）包进一块圆角卡片，
        // 顶边在进度条之上、右缘贴窗口、底边贴窗口下；左缘与左侧按钮列留出 28 像素间距，
        // 代替分割线分区。
        fill(
            target,
            Rect {
                x: 328.0,
                y: 124.0 + rise,
                w: width - 356.0,
                h: height - 148.0 - rise,
            },
            16.0,
            palette.card,
        );
        // 步进器相对卡片面板水平居中，不再借用旧内容列的坐标系。
        paint_stepper(target, app, palette, 328.0 + (width - 356.0) / 2.0, rise);
        match app.step {
            0 => paint_method(target, app, palette, width, height, rise),
            1 => paint_pick(target, app, palette, width, height, rise),
            2 => paint_protocol(target, app, palette, width, height, rise),
            _ => {
                // 显示页：名称行放到步进器标签下方，避开进度条；返回/保存统一
                // 放右下角，与协议页同一套位置（贴内容列右缘，底边 height-116）。
                let (left, _t3, _b3) = wizard_geom(width, height, rise);
                draw(
                    target,
                    &app.painter.small,
                    "名称",
                    Rect {
                        x: left,
                        y: 232.0 + rise,
                        w: 56.0,
                        h: 30.0,
                    },
                    palette.muted,
                );
                let _extra = paint_icon_row(target, app, palette, left, 282.0 + rise, left + col_w);
                let btn_y = height - 116.0 + rise;
                button(
                    target,
                    app,
                    Rect {
                        x: left + col_w - 88.0 - 12.0 - 76.0,
                        y: btn_y,
                        w: 76.0,
                        h: 36.0,
                    },
                    "返回",
                    false,
                    palette,
                    Hit::Back,
                );
                button(
                    target,
                    app,
                    Rect {
                        x: left + col_w - 88.0,
                        y: btn_y,
                        w: 88.0,
                        h: 36.0,
                    },
                    "保存",
                    true,
                    palette,
                    Hit::Save,
                );
            }
        }
    }
    // 设备列表被取出来画过了，必须还回去：漏掉这一句的话第一帧还有两台设备，
    // 之后每次重绘（悬停、动画、轮询）列表都是空的，看起来就是设备时有时无。
    app.cards = cards;
}

/// 向导顶部的进度步进器：四个节点连成一条进度轨，只表示「走到哪一步」，
/// 不可点击；导航靠「方式」按钮和协议页底部的返回/下一步。
fn paint_stepper(
    target: &ID2D1RenderTarget,
    app: &mut App,
    palette: &Palette,
    card_cx: f32,
    rise: f32,
) {
    let labels = ["方式", "选择", "协议", "显示"];
    let radius = 11.0;
    let spacing = 130.0;
    let cy = 176.0 + rise;
    let step = app.step as usize;
    // 进度条相对卡片面板水平居中。
    let cx0 = card_cx - spacing * 1.5;
    // 先画节点之间的连接线，再画节点圆压在上面，最后画数字和标签。
    for index in 0..labels.len() {
        if index + 1 >= labels.len() {
            continue;
        }
        let cx = cx0 + index as f32 * spacing;
        let color = if index < step {
            mix(palette.accent, palette.bg, 0.45)
        } else {
            mix(palette.line, palette.bg, 0.55)
        };
        fill(
            target,
            Rect {
                x: cx + radius,
                y: cy - 1.0,
                w: spacing - radius * 2.0,
                h: 2.0,
            },
            0.0,
            color,
        );
    }
    for (index, label) in labels.iter().enumerate() {
        let cx = cx0 + index as f32 * spacing;
        let done = index < step;
        let current = index == step;
        if current {
            // 当前节点外圈一圈淡光环，和已完成的实心圆区分开。
            ellipse_alpha(
                target,
                cx,
                cy,
                radius + 5.0,
                radius + 5.0,
                palette.accent,
                0.18,
            );
        }
        let disc = if done || current {
            palette.accent
        } else {
            palette.control
        };
        ellipse_alpha(target, cx, cy, radius, radius, disc, 1.0);
        draw(
            target,
            &app.painter.small_center,
            &(index + 1).to_string(),
            Rect {
                x: cx - radius,
                y: cy - radius,
                w: radius * 2.0,
                h: radius * 2.0,
            },
            if done || current {
                palette.accent_ink
            } else {
                palette.muted
            },
        );
        draw(
            target,
            &app.painter.small_center,
            label,
            Rect {
                x: cx - 40.0,
                y: cy + radius + 3.0,
                w: 80.0,
                h: 16.0,
            },
            if current { palette.text } else { palette.muted },
        );
    }
}

/// 向导内容几何：内容列在面板内水平居中；top/bottom 为垂直可用区（进度条带下、按钮行上）。
/// 面板左缘 328、宽 width-356（右缘贴 width-28），列宽两侧各留 8 像素。
/// 向导内容列宽。卡片两侧留白随窗口宽度增长但封顶 24px，宽窗口下内容不再
/// 浮在卡片中间；最小窗口 880 时留白 8px，保证左下动作按钮与右下导航按钮不相撞。
fn col_width(width: f32) -> f32 {
    let dead = (((width - 356.0) - 508.0) / 2.0).clamp(8.0, 24.0);
    (width - 356.0) - 2.0 * dead
}

fn wizard_geom(width: f32, height: f32, rise: f32) -> (f32, f32, f32) {
    let col_w = col_width(width);
    let left = 328.0 + ((width - 356.0) - col_w) / 2.0;
    let top = 228.0 + rise;
    let bottom = height - 116.0 + rise;
    (left, top, bottom)
}

fn paint_method(
    target: &ID2D1RenderTarget,
    app: &mut App,
    palette: &Palette,
    width: f32,
    height: f32,
    rise: f32,
) {
    let (left, top, bottom) = wizard_geom(width, height, rise);
    let col_w = col_width(width);
    // 方式块（标题→说明，总高 236）在可用区内垂直居中。
    let mt = top + (bottom - top - 236.0) / 2.0;
    draw(
        target,
        &app.painter.body,
        "先选择一种导入方式",
        Rect {
            x: left,
            y: mt,
            w: col_w,
            h: 30.0,
        },
        palette.text,
    );
    draw(
        target,
        &app.painter.small,
        "两种方式都会验证设备是否真的能读出电量，读到之前不能保存。",
        Rect {
            x: left,
            y: mt + 48.0,
            w: col_w,
            h: 24.0,
        },
        palette.muted,
    );
    let half = (col_w - 24.0) / 2.0;
    button_fill(
        target,
        app,
        Rect {
            x: left,
            y: mt + 96.0,
            w: half,
            h: 76.0,
        },
        "AI 分析",
        palette.accent,
        palette.accent_ink,
        palette,
        Hit::Method(true),
    );
    button_fill(
        target,
        app,
        Rect {
            x: left + half + 24.0,
            y: mt + 96.0,
            w: half,
            h: 76.0,
        },
        "JSON 导入",
        mix(palette.card, palette.text, 0.06),
        palette.text,
        palette,
        Hit::Method(false),
    );
    draw(
        target,
        &app.painter.small,
        "选择设备 → 复制提示词 → AI 生成协议",
        Rect {
            x: left,
            y: mt + 196.0,
            w: half,
            h: 40.0,
        },
        palette.muted,
    );
    draw(
        target,
        &app.painter.small,
        "粘贴已有 JSON，直接验证",
        Rect {
            x: left + half + 24.0,
            y: mt + 196.0,
            w: half,
            h: 40.0,
        },
        palette.muted,
    );
}

fn paint_protocol(
    target: &ID2D1RenderTarget,
    app: &mut App,
    palette: &Palette,
    width: f32,
    height: f32,
    rise: f32,
) {
    let (left, top, _bottom) = wizard_geom(width, height, rise);
    let col_w = col_width(width);
    if app.ai_flow {
        draw(
            target,
            &app.painter.small,
            "证据",
            Rect {
                x: left,
                y: top,
                w: 56.0,
                h: 52.0,
            },
            palette.muted,
        );
        draw(
            target,
            &app.painter.small,
            "预期电量",
            Rect {
                x: left,
                y: top + 72.0,
                w: 76.0,
                h: 28.0,
            },
            palette.muted,
        );
        draw(
            target,
            &app.painter.small,
            "驱动",
            Rect {
                x: left + 192.0,
                y: top + 72.0,
                w: 56.0,
                h: 28.0,
            },
            palette.muted,
        );
        draw(
            target,
            &app.painter.small,
            "协议 JSON",
            Rect {
                x: left,
                y: top + 144.0,
                w: 130.0,
                h: 26.0,
            },
            palette.muted,
        );
    } else {
        draw(
            target,
            &app.painter.small,
            "协议 JSON",
            Rect {
                x: left,
                y: top,
                w: 130.0,
                h: 26.0,
            },
            palette.muted,
        );
    }
    // 底部按钮行：左侧动作按钮，右侧「返回 / 下一步」贴内容列右缘，离窗口右缘留足间距。
    let btn_y = height - 116.0 + rise;
    let mut bx = left;
    if app.ai_flow {
        button(
            target,
            app,
            Rect {
                x: bx,
                y: btn_y,
                w: 104.0,
                h: 36.0,
            },
            "复制提示词",
            false,
            palette,
            Hit::Prompt,
        );
        bx += 104.0 + 12.0;
    }
    button(
        target,
        app,
        Rect {
            x: bx,
            y: btn_y,
            w: 76.0,
            h: 36.0,
        },
        "粘贴",
        false,
        palette,
        Hit::Paste,
    );
    bx += 76.0 + 12.0;
    button(
        target,
        app,
        Rect {
            x: bx,
            y: btn_y,
            w: 116.0,
            h: 36.0,
        },
        "读取并试读",
        false,
        palette,
        Hit::Job("test"),
    );
    button(
        target,
        app,
        Rect {
            x: left + col_w - 88.0,
            y: btn_y,
            w: 88.0,
            h: 36.0,
        },
        "下一步",
        app.proved,
        palette,
        Hit::Next,
    );
    button(
        target,
        app,
        Rect {
            x: left + col_w - 88.0 - 12.0 - 76.0,
            y: btn_y,
            w: 76.0,
            h: 36.0,
        },
        "返回",
        false,
        palette,
        Hit::Back,
    );
}

fn paint_pick(
    target: &ID2D1RenderTarget,
    app: &mut App,
    palette: &Palette,
    width: f32,
    height: f32,
    rise: f32,
) {
    let (left, _top, _bottom) = wizard_geom(width, height, rise);
    let col_w = col_width(width);
    // 标题放在步进器标签（190..206）下方，避免与「方式」节点标签叠在一起。
    draw(
        target,
        &app.painter.body,
        "选择要分析的设备",
        Rect {
            x: left,
            y: 224.0 + rise,
            w: col_w,
            h: 30.0,
        },
        palette.text,
    );
    // 只有真的在接入新设备时才报扫描进度，普通打开这一页不假装在扫描。
    let status = if !app.adding {
        "点左边的「新建设备」开始扫描。".to_owned()
    } else if app.job.is_some() && app.candidates.is_empty() {
        "正在列出设备…".to_owned()
    } else {
        format!("已找到 {} 个可接入设备 · 每 2 秒刷新", app.candidates.len())
    };
    draw(
        target,
        &app.painter.small,
        &status,
        Rect {
            x: left,
            y: 266.0 + rise,
            w: col_w,
            h: 24.0,
        },
        palette.muted,
    );
    // 列表块在状态行与下一步按钮之间垂直居中。
    let list_h = app.candidates.len() as f32 * 50.0;
    let region_top = 296.0 + rise;
    let region_bottom = height - 116.0 + rise;
    let mut y = region_top + ((region_bottom - region_top - list_h) / 2.0).max(0.0);
    let candidates = std::mem::take(&mut app.candidates);
    for (index, item) in candidates.iter().enumerate() {
        // 底部要给提示药丸留出位置，列表和「下一步」都往上让一档。
        if y > height - 148.0 + rise {
            break;
        }
        let rect = Rect {
            x: left,
            y,
            w: col_w,
            h: 38.0,
        };
        let on = app.pick == Some(index);
        let slot = app.hits.len();
        let glow = app.glow.get(slot).copied().unwrap_or(0.0);
        let base = if on {
            mix(palette.card, palette.accent, 0.20)
        } else {
            palette.card
        };
        fill(
            target,
            rect,
            6.0,
            mix(base, palette.control_hover, if on { 0.0 } else { glow }),
        );
        if on {
            fill(
                target,
                Rect {
                    x: rect.x,
                    y: rect.y + 10.0,
                    w: 3.0,
                    h: rect.h - 20.0,
                },
                1.5,
                palette.accent,
            );
        } else {
            stroke(target, rect, 6.0, palette.line);
        }
        // 选中行用强调色底的浅色字，其余行用正文色。
        let ink = if on { palette.accent_ink } else { palette.text };
        let label = format!(
            "{}    {:04X}:{:04X}    {} 个接口",
            item.name, item.vid, item.pid, item.interfaces
        );
        draw(target, &app.painter.center, &label, rect, ink);
        app.hits.push((rect, Hit::Candidate(index)));
        y += 50.0;
    }
    app.candidates = candidates;
    // 返回/下一步与协议页统一：贴右下角（贴内容列右缘，底边 height-116），主按钮在右。
    let btn_y = height - 116.0 + rise;
    button(
        target,
        app,
        Rect {
            x: left + col_w - 88.0 - 12.0 - 76.0,
            y: btn_y,
            w: 76.0,
            h: 36.0,
        },
        "返回",
        false,
        palette,
        Hit::Back,
    );
    button(
        target,
        app,
        Rect {
            x: left + col_w - 88.0,
            y: btn_y,
            w: 88.0,
            h: 36.0,
        },
        "下一步",
        app.pick.is_some(),
        palette,
        Hit::AcceptPick,
    );
}

fn paint_icon_row(
    target: &ID2D1RenderTarget,
    app: &mut App,
    palette: &Palette,
    x0: f32,
    y: f32,
    right: f32,
) -> f32 {
    chip(
        target,
        app,
        Rect {
            x: x0,
            y,
            w: 72.0,
            h: 34.0,
        },
        "启用",
        app.enabled,
        palette,
        Hit::ToggleForm("enabled"),
    );
    chip(
        target,
        app,
        Rect {
            x: x0 + 80.0,
            y,
            w: 72.0,
            h: 34.0,
        },
        "托盘",
        app.tray,
        palette,
        Hit::ToggleForm("tray"),
    );
    let mut x = x0 + 166.0;
    let mut row = y;
    let icons = std::mem::take(&mut app.icons);
    for kind in icons.iter().take(8) {
        let label = icon_label(kind);
        let width = (label.chars().count() as f32 * 17.0 + 58.0).clamp(92.0, 160.0);
        if x + width > right && x > x0 + 166.0 {
            x = x0;
            row += 44.0;
        }
        icon_chip(
            target,
            app,
            Rect {
                x,
                y: row,
                w: width,
                h: 34.0,
            },
            kind,
            &label,
            app.icon == *kind,
            palette,
        );
        x += width + 8.0;
    }
    app.icons = icons;
    // 窗口窄的时候图标会换成两行，返回多出来的高度，下面好让位。
    row - y
}

/// 和设备表单同一套换行算法，只算高度不画，用来给编辑框和预览卡定位。
fn icon_row_extra(icons: &[String], x0: f32, right: f32) -> f32 {
    let mut x = x0 + 166.0;
    let mut row = 0.0;
    for kind in icons.iter().take(8) {
        let width = (icon_label(kind).chars().count() as f32 * 17.0 + 58.0).clamp(92.0, 160.0);
        if x + width > right && x > x0 + 166.0 {
            x = x0;
            row += 44.0;
        }
        x += width + 8.0;
    }
    row
}

/// 图标种类是配置里存的英文键，界面上换成中文名词。
fn icon_label(kind: &str) -> String {
    match kind {
        "mouse" => "鼠标".to_owned(),
        "keyboard" => "键盘".to_owned(),
        "headphone" => "耳机".to_owned(),
        "gamepad" => "手柄".to_owned(),
        "device" => "设备".to_owned(),
        "custom" => "自定义".to_owned(),
        other => other.to_owned(),
    }
}

/// 带小图标的胶囊按钮：左边画记号，右边写字，选中态和 chip 一致。
fn icon_chip(
    target: &ID2D1RenderTarget,
    app: &mut App,
    rect: Rect,
    kind: &str,
    label: &str,
    on: bool,
    palette: &Palette,
) {
    let slot = app.hits.len();
    let glow = app.glow.get(slot).copied().unwrap_or(0.0);
    let down = app.press == Some(slot);
    let base = if on {
        mix(palette.accent, palette.text, glow * 0.12)
    } else {
        mix(palette.control, palette.control_hover, glow)
    };
    let fill_color = if down {
        mix(base, palette.bg, 0.25)
    } else {
        base
    };
    fill(target, rect, CONTROL_RADIUS, fill_color);
    if on {
        stroke(
            target,
            rect,
            CONTROL_RADIUS,
            mix(palette.accent, palette.text, glow * 0.12),
        );
    } else {
        stroke(
            target,
            rect,
            CONTROL_RADIUS,
            mix(palette.line, palette.muted, 0.22 + glow * 0.3),
        );
    }
    let ink = if on { palette.accent_ink } else { palette.text };
    let hole = fill_color;
    if kind == "custom" && !app.icon_path.is_empty() {
        // 自定义图标直接用用户那张图当缩略图，比画一个记号更直观。
        let path = app.icon_path.clone();
        let dpi = app.dpi;
        draw_art(
            target,
            &mut app.painter,
            &path,
            Rect {
                x: rect.x + 8.0,
                y: rect.y + 7.0,
                w: 20.0,
                h: 20.0,
            },
            dpi,
        );
    } else {
        paint_mark(target, kind, rect.x + 18.0, rect.y + 8.0, ink, hole);
    }
    draw(
        target,
        &app.painter.center,
        label,
        Rect {
            x: rect.x + 30.0,
            y: rect.y,
            w: rect.w - 38.0,
            h: rect.h,
        },
        ink,
    );
    app.hits.push((rect, Hit::IconKind(kind.to_owned())));
}

fn row(target: &ID2D1RenderTarget, app: &App, palette: &Palette, y: f32, title: &str, hint: &str) {
    draw(
        target,
        &app.painter.body,
        title,
        Rect {
            x: RAIL + 28.0,
            y,
            w: 460.0,
            h: 30.0,
        },
        palette.text,
    );
    draw(
        target,
        &app.painter.small,
        hint,
        Rect {
            x: RAIL + 28.0,
            y: y + 30.0,
            w: 700.0,
            h: 24.0,
        },
        palette.muted,
    );
}

/// 一条 1 像素的分隔线。
/// 把绘制裁进一条矩形里。滚动的内容用它挡住页首，不然文字会画到标题上。
fn clip_push(target: &ID2D1RenderTarget, rect: Rect) {
    // SAFETY: target is the render target of the current frame and BeginDraw has been called.
    // Every push is paired with a clip_pop on the same path.
    unsafe { target.PushAxisAlignedClip(&rect_f(rect), D2D1_ANTIALIAS_MODE_ALIASED) };
}

fn clip_pop(target: &ID2D1RenderTarget) {
    // SAFETY: balances the matching clip_push in the same function.
    unsafe { target.PopAxisAlignedClip() };
}

fn button(
    target: &ID2D1RenderTarget,
    app: &mut App,
    rect: Rect,
    label: &str,
    primary: bool,
    palette: &Palette,
    hit: Hit,
) {
    let danger = matches!(hit, Hit::Delete);
    let slot = app.hits.len();
    let glow = app.glow.get(slot).copied().unwrap_or(0.0);
    let fill_color = if danger {
        mix(
            mix(palette.control, palette.bad, 0.14),
            palette.bad,
            glow * 0.12,
        )
    } else if primary {
        mix(palette.accent, palette.text, glow * 0.12)
    } else {
        mix(palette.control, palette.control_hover, glow)
    };
    let ink = if danger {
        palette.bad
    } else if primary {
        palette.accent_ink
    } else {
        palette.text
    };
    button_fill(target, app, rect, label, fill_color, ink, palette, hit);
    if !primary {
        stroke(
            target,
            rect,
            CONTROL_RADIUS,
            if danger {
                palette.bad
            } else {
                mix(palette.line, palette.muted, 0.22 + glow * 0.3)
            },
        );
    }
}

/// 带自定义底色/字色的按钮；无描边、无背景 patch，按下时整体压暗。
#[allow(clippy::too_many_arguments)]
fn button_fill(
    target: &ID2D1RenderTarget,
    app: &mut App,
    rect: Rect,
    label: &str,
    fill_color: [u8; 3],
    ink: [u8; 3],
    palette: &Palette,
    hit: Hit,
) {
    let slot = app.hits.len();
    let down = app.press == Some(slot);
    let fill_color = if down {
        mix(fill_color, palette.bg, 0.25)
    } else {
        fill_color
    };
    fill(target, rect, CONTROL_RADIUS, fill_color);
    draw(target, &app.painter.button, label, rect, ink);
    app.hits.push((rect, hit));
}

fn chip(
    target: &ID2D1RenderTarget,
    app: &mut App,
    rect: Rect,
    label: &str,
    on: bool,
    palette: &Palette,
    hit: Hit,
) {
    let slot = app.hits.len();
    let glow = app.glow.get(slot).copied().unwrap_or(0.0);
    let down = app.press == Some(slot);
    let fill_color = if on {
        mix(palette.accent, palette.text, glow * 0.12)
    } else {
        mix(palette.control, palette.control_hover, glow)
    };
    let fill_color = if down {
        mix(fill_color, palette.bg, 0.25)
    } else {
        fill_color
    };
    fill(target, rect, CONTROL_RADIUS, fill_color);
    if on {
        stroke(
            target,
            rect,
            CONTROL_RADIUS,
            mix(palette.accent, palette.text, glow * 0.12),
        );
    } else {
        stroke(
            target,
            rect,
            CONTROL_RADIUS,
            mix(palette.line, palette.muted, 0.22 + glow * 0.3),
        );
    }
    draw(
        target,
        &app.painter.center,
        label,
        rect,
        if on { palette.accent_ink } else { palette.text },
    );
    app.hits.push((rect, hit));
}

/// 药丸开关：底色跟着滑块从灰渐到强调色，滑块自己带着缓动走。
fn pill_switch(target: &ID2D1RenderTarget, app: &mut App, palette: &Palette, rect: Rect) {
    let slot = app.hits.len();
    let glow = app.glow.get(slot).copied().unwrap_or(0.0);
    let on = app.autostart == "enabled";
    let knob = app.auto_knob;
    let track = mix(palette.control, palette.accent, knob);
    fill(
        target,
        rect,
        rect.h / 2.0,
        mix(track, palette.control_hover, glow * 0.2),
    );
    stroke(
        target,
        rect,
        rect.h / 2.0,
        mix(palette.line, palette.accent, knob),
    );
    // 滑块：关着偏白，开着是强调色上的白圆。
    let radius = rect.h / 2.0 - 4.0;
    let cx = rect.x + rect.h / 2.0 + knob * (rect.w - rect.h);
    let ink = [0xff, 0xff, 0xff];
    ellipse_alpha(
        target,
        cx,
        rect.y + rect.h / 2.0,
        radius + 1.5,
        radius + 1.5,
        [0x00, 0x00, 0x00],
        0.10,
    );
    ellipse_alpha(target, cx, rect.y + rect.h / 2.0, radius, radius, ink, 1.0);
    app.hits.push((rect, Hit::Autostart(!on)));
}

fn summary_line(app: &App) -> String {
    if app.stale {
        return format!("第 {} 次发布 · 快照已过期", app.sequence);
    }
    if app.sequence == 0 {
        return "还没有快照".to_owned();
    }
    let age = (chrono::Local::now().timestamp_millis() - app.published_ms).max(0) / 1000;
    let when = if age < 5 {
        "刚刚".to_owned()
    } else if age < 60 {
        format!("{age} 秒前")
    } else {
        format!("{} 分钟前", age / 60)
    };
    format!("第 {} 次发布 · {when}", app.sequence)
}

fn level_color(card: &Card, palette: &Palette) -> [u8; 3] {
    if card.charging {
        return palette.charge;
    }
    match card.percent {
        Some(value) if value < 20 => palette.bad,
        Some(value) if value < 60 => palette.warn,
        Some(_) => palette.accent,
        None => palette.line,
    }
}

fn card_from(value: &Value, readings: &Value) -> Card {
    let key = value.get("key").and_then(Value::as_str).unwrap_or("");
    let reading = readings.as_array().and_then(|items| {
        items
            .iter()
            .find(|item| item.get("key").and_then(Value::as_str) == Some(key))
    });
    let percent = reading
        .and_then(|item| item.get("percent"))
        .and_then(Value::as_u64)
        .and_then(|item| u8::try_from(item).ok());
    let status = reading
        .and_then(|item| item.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let message = reading
        .and_then(|item| item.get("message"))
        .and_then(Value::as_str)
        .filter(|item| !item.is_empty())
        .unwrap_or_else(|| {
            if reading.is_some() {
                status_label(status)
            } else {
                "还没有读数"
            }
        });
    let when = reading
        .and_then(|item| item.get("updated"))
        .and_then(Value::as_str)
        .map(short_ago)
        .unwrap_or_default();
    let status_line = if when.is_empty() {
        message.to_owned()
    } else {
        format!("{message} · {when}")
    };
    Card {
        key: key.to_owned(),
        name: value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("未命名")
            .to_owned(),
        status: status_line,
        percent,
        charging: status == "charging",
        enabled: value
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        tray: value
            .get("show_in_tray")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        icon: value
            .get("icon")
            .and_then(Value::as_str)
            .unwrap_or("device")
            .to_owned(),
        art: value
            .get("icon_path")
            .and_then(Value::as_str)
            .filter(|path| {
                !path.is_empty() && value.get("icon").and_then(Value::as_str) == Some("custom")
            })
            .unwrap_or("")
            .to_owned(),
    }
}

fn status_label(status: &str) -> &'static str {
    match status {
        "ok" => "正常",
        "charging" => "充电中",
        "offline" => "离线",
        "not_found" => "未找到",
        "sleeping" => "休眠",
        "unsupported" => "协议不受支持",
        "busy" => "设备忙",
        "error" => "读取失败",
        "disabled" => "已停用",
        _ => "未知",
    }
}

fn short_ago(iso: &str) -> String {
    let Ok(then) = chrono::DateTime::parse_from_rfc3339(iso) else {
        return String::new();
    };
    let age = (chrono::Local::now().timestamp() - then.timestamp()).max(0);
    if age < 5 {
        "刚刚".to_owned()
    } else if age < 60 {
        format!("{age} 秒前")
    } else {
        format!("{} 分钟前", age / 60)
    }
}

fn draw_art(target: &ID2D1RenderTarget, painter: &mut Painter, path: &str, dest: Rect, dpi: u32) {
    if !painter.glyphs.contains_key(path) {
        let Ok(image) = crate::icon::custom_glyph_rgba(std::path::Path::new(path), 160) else {
            return;
        };
        let Ok(bitmap) = rgba_bitmap(target, &image, dpi as f32) else {
            return;
        };
        painter.glyphs.insert(path.to_owned(), bitmap);
    }
    let Some(bitmap) = painter.glyphs.get(path) else {
        return;
    };
    let side = dest.w.min(dest.h).min(260.0);
    let placed = Rect {
        x: dest.x + (dest.w - side) * 0.5,
        y: dest.y + dest.h - side,
        w: side,
        h: side,
    };
    // SAFETY: the bitmap was created on this render target and outlives the draw.
    unsafe {
        target.DrawBitmap(
            bitmap,
            Some(&rect_f(placed)),
            1.0,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
    }
}

fn rgba_bitmap(
    target: &ID2D1RenderTarget,
    image: &image::RgbaImage,
    dpi: f32,
) -> Result<ID2D1Bitmap> {
    let width = image.width();
    let height = image.height();
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for pixel in image.pixels() {
        let alpha = u32::from(pixel[3]);
        pixels.push(((u32::from(pixel[2]) * alpha) / 255) as u8);
        pixels.push(((u32::from(pixel[1]) * alpha) / 255) as u8);
        pixels.push(((u32::from(pixel[0]) * alpha) / 255) as u8);
        pixels.push(pixel[3]);
    }
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: windows::Win32::Graphics::Direct2D::Common::D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: dpi,
        dpiY: dpi,
    };
    // SAFETY: pixels outlive the call; pitch is four bytes per pixel.
    unsafe {
        target
            .CreateBitmap(
                D2D_SIZE_U { width, height },
                Some(pixels.as_ptr().cast()),
                width * 4,
                &props,
            )
            .map_err(|error| BatteryTrayError::Gui(error.to_string()))
    }
}

fn paint_mark(
    target: &ID2D1RenderTarget,
    kind: &str,
    cx: f32,
    top: f32,
    ink: [u8; 3],
    hole: [u8; 3],
) {
    match kind {
        "keyboard" | "connect" => {
            fill(
                target,
                Rect {
                    x: cx - 11.0,
                    y: top + 6.0,
                    w: 22.0,
                    h: 10.0,
                },
                2.0,
                ink,
            );
            for offset in [-8.0_f32, -2.0, 4.0] {
                fill(
                    target,
                    Rect {
                        x: cx + offset,
                        y: top + 8.0,
                        w: 4.0,
                        h: 3.0,
                    },
                    1.0,
                    hole,
                );
            }
        }
        "gamepad" | "settings" => {
            fill(
                target,
                Rect {
                    x: cx - 8.0,
                    y: top + 2.0,
                    w: 16.0,
                    h: 16.0,
                },
                8.0,
                ink,
            );
            fill(
                target,
                Rect {
                    x: cx - 3.0,
                    y: top + 7.0,
                    w: 6.0,
                    h: 6.0,
                },
                3.0,
                hole,
            );
        }
        "mouse" => {
            fill(
                target,
                Rect {
                    x: cx - 6.0,
                    y: top,
                    w: 12.0,
                    h: 18.0,
                },
                6.0,
                ink,
            );
            fill(
                target,
                Rect {
                    x: cx - 1.0,
                    y: top + 3.0,
                    w: 2.0,
                    h: 5.0,
                },
                1.0,
                hole,
            );
        }
        "headphone" => {
            // 头梁加两只耳罩。
            fill(
                target,
                Rect {
                    x: cx - 9.0,
                    y: top + 1.0,
                    w: 18.0,
                    h: 5.0,
                },
                2.5,
                ink,
            );
            fill(
                target,
                Rect {
                    x: cx - 10.0,
                    y: top + 4.0,
                    w: 4.0,
                    h: 9.0,
                },
                2.0,
                ink,
            );
            fill(
                target,
                Rect {
                    x: cx + 6.0,
                    y: top + 4.0,
                    w: 4.0,
                    h: 9.0,
                },
                2.0,
                ink,
            );
        }
        "custom" => {
            // 一颗菱形，表示用户自己挑的图。
            fill(
                target,
                Rect {
                    x: cx - 2.0,
                    y: top,
                    w: 4.0,
                    h: 18.0,
                },
                1.0,
                ink,
            );
            fill(
                target,
                Rect {
                    x: cx - 5.0,
                    y: top + 4.0,
                    w: 10.0,
                    h: 10.0,
                },
                1.0,
                ink,
            );
            fill(
                target,
                Rect {
                    x: cx - 8.0,
                    y: top + 7.0,
                    w: 16.0,
                    h: 4.0,
                },
                1.0,
                ink,
            );
            fill(
                target,
                Rect {
                    x: cx - 1.0,
                    y: top + 7.0,
                    w: 2.0,
                    h: 4.0,
                },
                0.5,
                hole,
            );
        }
        _ => {
            fill(
                target,
                Rect {
                    x: cx - 7.0,
                    y: top,
                    w: 14.0,
                    h: 20.0,
                },
                3.0,
                ink,
            );
            fill(
                target,
                Rect {
                    x: cx - 4.0,
                    y: top + 3.0,
                    w: 8.0,
                    h: 10.0,
                },
                1.0,
                hole,
            );
        }
    }
}

fn autostart_hint(state: &str) -> String {
    match state {
        "enabled" => "已开启。下次登录会启动托盘。".to_owned(),
        "disabled" => "快捷方式在，但启动项被关掉了。".to_owned(),
        _ => "未开启。".to_owned(),
    }
}

fn message_of(value: &Value) -> String {
    value
        .get("error")
        .or_else(|| value.get("message"))
        .and_then(Value::as_str)
        .unwrap_or(if value.get("ok").and_then(Value::as_bool) == Some(false) {
            "失败。"
        } else {
            ""
        })
        .to_owned()
}

fn map_one(key: &str, value: Value) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(key.to_owned(), value);
    map
}

fn map_kv(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let text = text.trim().trim_start_matches('#');
    if text.len() != 6 {
        return None;
    }
    Some([
        u8::from_str_radix(&text[0..2], 16).ok()?,
        u8::from_str_radix(&text[2..4], 16).ok()?,
        u8::from_str_radix(&text[4..6], 16).ok()?,
    ])
}

fn system_light() -> bool {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme"))
        .map(|value| value != 0)
        .unwrap_or(false)
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(from: [u8; 3], to: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    [0, 1, 2].map(|index| {
        (f32::from(from[index]) + (f32::from(to[index]) - f32::from(from[index])) * t).round() as u8
    })
}

fn colorref(rgb: [u8; 3]) -> u32 {
    u32::from(rgb[0]) | (u32::from(rgb[1]) << 8) | (u32::from(rgb[2]) << 16)
}

fn dip(px: i32, dpi: u32) -> f32 {
    px as f32 * 96.0 / dpi.max(96) as f32
}

fn physical(value: f32, dpi: u32) -> i32 {
    (value * dpi.max(96) as f32 / 96.0).round() as i32
}

fn noted_bool(value: BOOL, what: &str) {
    if !value.as_bool() {
        crate::diag!("{what} 失败");
    }
}

fn noted_result<T>(value: windows::core::Result<T>, what: &str) {
    if let Err(error) = value {
        crate::diag!("{what} 失败：{error}");
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn child_edit(parent: HWND, multiline: bool, readonly: bool) -> HWND {
    let class = wide("EDIT");
    let mut style = WS_CHILD.0;
    if multiline {
        // No ES_AUTOHSCROLL: a multiline edit then wraps, matching the WebView textarea.
        // No ES_AUTOVSCROLL/WS_VSCROLL: 原生滚动条在深色模式下渲染成白色，直接去掉；
        // 内容超出时裁剪显示，整页仍可用滚轮滚动。
        style |= ES_MULTILINE;
    } else {
        style |= ES_AUTOHSCROLL;
    }
    if readonly {
        style |= ES_READONLY;
    }
    // SAFETY: the class name outlives the call. A null result is an invisible missing field.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(style),
            0,
            0,
            10,
            10,
            parent,
            None,
            None,
            None,
        )
    }
    .unwrap_or(HWND::default());
    if !hwnd.is_invalid() {
        // Subclassing lets focus changes repaint the parent immediately, instead of waiting for the next beat.
        // SAFETY: the system EDIT class's original wndproc value is valid while the window lives.
        let orig = unsafe { GetWindowLongPtrW(hwnd, GWLP_WNDPROC) };
        if orig != 0 {
            let proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT = edit_subclass_proc;
            // SAFETY: proc has the window-proc signature; the window accepts a new proc.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, std::mem::transmute::<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT, isize>(proc))
            };
            EDIT_ORIG.with(|slot| slot.borrow_mut().push((hwnd.0 as isize, orig)));
        }
    }
    hwnd
}

/// EDIT subclass proc: on focus gain/loss tell the parent window to repaint at once; everything else
/// is forwarded to the system EDIT proc. Never borrows APP: paint may hold it at this moment.
unsafe extern "system" fn edit_subclass_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_SETFOCUS || msg == WM_KILLFOCUS {
        if let Ok(parent) = unsafe { GetParent(hwnd) } {
            // SAFETY: parent handle came from GetParent on a live child window.
            noted_bool(unsafe { InvalidateRect(parent, None, false) }, "Notify parent window of focus change");
        }
    }
    let key = hwnd.0 as isize;
    let orig = EDIT_ORIG
        .with(|slot| slot.borrow().iter().find(|(handle, _)| *handle == key).map(|(_, proc)| *proc));
    if let Some(orig) = orig {
        // SAFETY: orig is the value read from GetWindowLongPtrW for this window and is still its proc.
        // SAFETY: orig is this window's original wndproc value with the window-proc signature.
        let orig_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT = unsafe {
            std::mem::transmute::<isize, unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>(orig)
        };
        unsafe { orig_proc(hwnd, msg, wparam, lparam) }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

fn field_width(x: f32, client: f32) -> f32 {
    (client - 28.0 - x).max(80.0)
}

fn place(hwnd: HWND, dpi: u32, x: f32, y: f32, w: f32, h: f32, visible: bool) {
    if hwnd.is_invalid() {
        return;
    }
    record_box(hwnd, Rect { x, y, w, h }, visible);
    let x = physical(x, dpi);
    let y = physical(y, dpi);
    let w = physical(w, dpi).max(1);
    let h = physical(h, dpi).max(1);
    let (same_box, shown) = child_box(hwnd)
        .map(|(left, top, width, height, shown)| {
            ((left, top, width, height) == (x, y, w, h), shown)
        })
        .unwrap_or((false, false));
    if same_box && shown == visible {
        return;
    }
    let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
    if same_box {
        flags |= SWP_NOMOVE | SWP_NOSIZE;
    }
    if shown != visible {
        flags |= SET_WINDOW_POS_FLAGS(if visible {
            SWP_SHOWWINDOW
        } else {
            SWP_HIDEWINDOW
        });
    }
    // SAFETY: hwnd is a child edit of the studio window. Unchanged boxes are skipped above,
    // so a hover repaint does not hide and show the edit.
    let moved = unsafe { SetWindowPos(hwnd, None, x, y, w, h, flags) };
    let moved_ok = moved.is_ok();
    noted_result(moved, "移动输入框");
    // 原生 EDIT 是方角：尺寸变了就重裁圆角区域，和按钮圆角一致；
    // 去掉 WS_BORDER 后靠底色和焦点圆环给轮廓。
    if !same_box && moved_ok {
        let radius = physical(CONTROL_RADIUS, dpi);
        let region = unsafe { CreateRoundRectRgn(0, 0, w + 1, h + 1, radius * 2, radius * 2) };
        if region.is_invalid() {
            crate::diag!("创建输入框圆角区域失败");
        } else {
            // SAFETY: SetWindowRgn 成功时区域归系统，失败时归调用方，需删除。
            let set = unsafe { SetWindowRgn(hwnd, region, BOOL::from(true)) };
            if set == 0 {
                let _deleted = unsafe { DeleteObject(HGDIOBJ(region.0)) };
            }
        }
    }
}

fn child_box(hwnd: HWND) -> Option<(i32, i32, i32, i32, bool)> {
    let mut rect = RECT::default();
    // SAFETY: rect is a local. The parent is the studio window that owns this edit.
    let parent = unsafe { GetParent(hwnd) }.ok()?;
    // SAFETY: rect is a local, hwnd is a live child HWND of this window.
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    let mut points = [
        windows::Win32::Foundation::POINT {
            x: rect.left,
            y: rect.top,
        },
        windows::Win32::Foundation::POINT {
            x: rect.right,
            y: rect.bottom,
        },
    ];
    // SAFETY: two points, mapped from the screen into the parent client area.
    unsafe { windows::Win32::Graphics::Gdi::MapWindowPoints(None, parent, &mut points) };
    // SAFETY: hwnd is a live window handle owned by this process.
    let shown = unsafe { IsWindowVisible(hwnd) }.as_bool();
    Some((
        points[0].x,
        points[0].y,
        points[1].x - points[0].x,
        points[1].y - points[0].y,
        shown,
    ))
}

fn set_edit(hwnd: HWND, text: &str) {
    if hwnd.is_invalid() {
        return;
    }
    let wide = wide(text);
    // SAFETY: the string outlives the call.
    let wrote = unsafe { SetWindowTextW(hwnd, PCWSTR(wide.as_ptr())) };
    noted_result(wrote, "写入输入框");
}

fn edit_text(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    // SAFETY: the length call only reads the control.
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    // SAFETY: buf is writable and large enough for the length just reported.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn copy_text(owner: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe extern "system" {
        fn OpenClipboard(hwnd: HWND) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, mem: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
        fn CloseClipboard() -> i32;
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut core::ffi::c_void;
        fn GlobalLock(mem: *mut core::ffi::c_void) -> *mut u16;
        fn GlobalUnlock(mem: *mut core::ffi::c_void) -> i32;
        fn GlobalFree(mem: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }
    // SAFETY: the clipboard calls are paired on this thread. On success the system owns the allocation.
    unsafe {
        if OpenClipboard(owner) == 0 {
            return false;
        }
        if EmptyClipboard() == 0 {
            let _ = CloseClipboard();
            return false;
        }
        let mem = GlobalAlloc(0x0002, wide.len() * 2);
        if mem.is_null() {
            let _ = CloseClipboard();
            return false;
        }
        let locked = GlobalLock(mem);
        if locked.is_null() {
            let _ = GlobalFree(mem);
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), locked, wide.len());
        let _ = GlobalUnlock(mem);
        let placed = !SetClipboardData(13, mem).is_null();
        if !placed {
            let _ = GlobalFree(mem);
        }
        let _ = CloseClipboard();
        placed
    }
}

fn paste_text(owner: HWND) -> Option<String> {
    unsafe extern "system" {
        fn OpenClipboard(hwnd: HWND) -> i32;
        fn GetClipboardData(format: u32) -> *mut core::ffi::c_void;
        fn CloseClipboard() -> i32;
        fn GlobalLock(mem: *mut core::ffi::c_void) -> *mut u16;
        fn GlobalUnlock(mem: *mut core::ffi::c_void) -> i32;
        fn GlobalSize(mem: *mut core::ffi::c_void) -> usize;
    }
    // SAFETY: the clipboard calls are paired on this thread; the locked pointer is only read.
    unsafe {
        if OpenClipboard(owner) == 0 {
            return None;
        }
        let mem = GetClipboardData(13);
        if mem.is_null() {
            let _ = CloseClipboard();
            return None;
        }
        let locked = GlobalLock(mem);
        if locked.is_null() {
            let _ = CloseClipboard();
            return None;
        }
        let units = GlobalSize(mem) / 2;
        let text = std::slice::from_raw_parts(locked, units)
            .iter()
            .take_while(|&&unit| unit != 0)
            .copied()
            .collect::<Vec<u16>>();
        let _ = GlobalUnlock(mem);
        let _ = CloseClipboard();
        Some(String::from_utf16_lossy(&text))
    }
}

fn edit_font() -> HFONT {
    let face = wide("Microsoft YaHei UI");
    // SAFETY: face outlives the call. A null font means the edit keeps the system font.
    unsafe {
        CreateFontW(
            -21,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            PCWSTR(face.as_ptr()),
        )
    }
}

fn text_format(
    write: &IDWriteFactory,
    size: f32,
    bold: bool,
    center: bool,
) -> Result<IDWriteTextFormat> {
    let family = wide("Microsoft YaHei UI");
    let locale = wide("zh-cn");
    let weight = if bold {
        DWRITE_FONT_WEIGHT_SEMI_BOLD
    } else {
        DWRITE_FONT_WEIGHT_NORMAL
    };
    // SAFETY: both strings are null-terminated and outlive the call.
    let format = unsafe {
        write
            .CreateTextFormat(
                PCWSTR(family.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                PCWSTR(locale.as_ptr()),
            )
            .map_err(|error| BatteryTrayError::Gui(error.to_string()))?
    };
    let align = if center {
        DWRITE_TEXT_ALIGNMENT_CENTER
    } else {
        DWRITE_TEXT_ALIGNMENT_LEADING
    };
    // SAFETY: the format was just created and is not shared yet.
    unsafe {
        format
            .SetTextAlignment(align)
            .map_err(|error| BatteryTrayError::Gui(error.to_string()))?;
        format
            .SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)
            .map_err(|error| BatteryTrayError::Gui(error.to_string()))?;
    }
    Ok(format)
}

fn clear(target: &ID2D1RenderTarget, rgb: [u8; 3]) {
    let color = color_f(rgb, 1.0);
    // SAFETY: Clear only writes this target's back buffer.
    unsafe { target.Clear(Some(&color)) };
}

fn fill(target: &ID2D1RenderTarget, rect: Rect, radius: f32, rgb: [u8; 3]) {
    let Ok(brush) = brush(target, rgb) else {
        return;
    };
    if radius <= 0.0 {
        let area = rect_f(rect);
        // SAFETY: the brush belongs to this target and outlives the call.
        unsafe { target.FillRectangle(&area, &brush) };
        return;
    }
    let rounded = D2D1_ROUNDED_RECT {
        rect: rect_f(rect),
        radiusX: radius,
        radiusY: radius,
    };
    // SAFETY: the brush belongs to this target and outlives the call.
    unsafe { target.FillRoundedRectangle(&rounded, &brush) };
}

/// 图标底下的柔和投影：几层同心椭圆由外向内叠不透明度，边缘自然虚化。
fn shadow(target: &ID2D1RenderTarget, cx: f32, cy: f32, rx: f32, ry: f32, palette: &Palette) {
    let ink = if palette.dark {
        [0x00, 0x00, 0x00]
    } else {
        [0x24, 0x38, 0x55]
    };
    let layers = 7;
    for index in 0..layers {
        let step = index as f32 / (layers - 1) as f32;
        let scale = 1.0 - 0.46 * step;
        ellipse_alpha(target, cx, cy, rx * scale, ry * scale, ink, 0.05);
    }
    // 中间再压一层更实的核心，让投影贴地，不至于糊成一片灰。
    ellipse_alpha(target, cx, cy + ry * 0.18, rx * 0.46, ry * 0.46, ink, 0.10);
}

fn ellipse_alpha(
    target: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    rgb: [u8; 3],
    alpha: f32,
) {
    if rx <= 0.0 || ry <= 0.0 {
        return;
    }
    let Ok(paint) = brush_alpha(target, rgb, alpha) else {
        return;
    };
    let shape = D2D1_ELLIPSE {
        point: D2D_POINT_2F { x: cx, y: cy },
        radiusX: rx,
        radiusY: ry,
    };
    // SAFETY: the brush belongs to this target and outlives the call.
    unsafe { target.FillEllipse(&shape, &paint) };
}

/// Page-header diffuse shadow: Apple-style toolbar soft projection, horizontal bands fading downward layer by layer.
fn diffuse_shadow(target: &ID2D1RenderTarget, rect: Rect, palette: &Palette) {
    let ink = if palette.dark { [0u8; 3] } else { [0x24, 0x38, 0x55] };
    for band in 0..8 {
        let alpha = 0.075 * 0.8f32.powi(band);
        if alpha < 0.004 {
            break;
        }
        let inset = 2.0 + band as f32 * 1.5;
        fill_alpha(
            target,
            Rect {
                x: rect.x + inset,
                y: rect.y + band as f32 * 3.0,
                w: (rect.w - inset * 2.0).max(0.0),
                h: 3.0,
            },
            0.0,
            ink,
            alpha,
        );
    }
}

fn fill_alpha(target: &ID2D1RenderTarget, rect: Rect, radius: f32, rgb: [u8; 3], alpha: f32) {
    let Ok(paint) = brush_alpha(target, rgb, alpha) else {
        return;
    };
    if radius <= 0.0 {
        let area = rect_f(rect);
        // SAFETY: the brush belongs to this target and outlives the call.
        unsafe { target.FillRectangle(&area, &paint) };
        return;
    }
    let rounded = D2D1_ROUNDED_RECT {
        rect: rect_f(rect),
        radiusX: radius,
        radiusY: radius,
    };
    // SAFETY: the brush belongs to this target and outlives the call.
    unsafe { target.FillRoundedRectangle(&rounded, &paint) };
}

/// The input boxes are borderless: when focused, draw a theme-color ring just outside the box, fading in/out over ~160ms.
fn draw_focus_rings(target: &ID2D1RenderTarget, palette: &Palette, app: &App) {
    // SAFETY: GetFocus returns only this thread's focused window handle, used for comparing against input box handles.
    let focus = unsafe { GetFocus() };
    let key = if focus.is_invalid() { isize::MAX } else { focus.0 as isize };
    let phase = |start: Instant| smoothstep((start.elapsed().as_secs_f32() / 0.16).clamp(0.0, 1.0));
    let gain = app.ring_at.map(phase).unwrap_or(0.0);
    if gain > 0.01 {
        // The ring contracts from 6px outward to 2.5px while fading in, hugging the rounded corners.
        let off = 6.0 + (2.5 - 6.0) * gain;
        let box_rect = EDIT_BOXES.with(|slot| {
            slot.borrow()
                .iter()
                .find(|(handle, _, visible)| *handle == key && *visible)
                .map(|(_, rect, _)| *rect)
        });
        if let Some(rect) = box_rect {
            stroke_alpha(
                target,
                Rect {
                    x: rect.x - off,
                    y: rect.y - off,
                    w: rect.w + off * 2.0,
                    h: rect.h + off * 2.0,
                },
                CONTROL_RADIUS + off,
                palette.accent,
                gain,
            );
        }
    }
    if let Some((rect, start)) = app.ring_lost {
        let leave = 1.0 - phase(start);
        if leave > 0.01 {
            // The lost-focus ring fades out at its final geometry.
            stroke_alpha(
                target,
                Rect {
                    x: rect.x - 2.5,
                    y: rect.y - 2.5,
                    w: rect.w + 5.0,
                    h: rect.h + 5.0,
                },
                CONTROL_RADIUS + 2.5,
                palette.accent,
                leave,
            );
        }
    }
}

fn stroke(target: &ID2D1RenderTarget, rect: Rect, radius: f32, rgb: [u8; 3]) {
    let Ok(brush) = brush(target, rgb) else {
        return;
    };
    let rounded = D2D1_ROUNDED_RECT {
        rect: rect_f(rect),
        radiusX: radius,
        radiusY: radius,
    };
    // SAFETY: the brush belongs to this target and outlives the call.
    unsafe { target.DrawRoundedRectangle(&rounded, &brush, 1.5, None) };
}

/// Stroke with alpha: used by the focus ring fade-in/out.
fn stroke_alpha(target: &ID2D1RenderTarget, rect: Rect, radius: f32, rgb: [u8; 3], alpha: f32) {
    let Ok(brush) = brush_alpha(target, rgb, alpha) else {
        return;
    };
    let rounded = D2D1_ROUNDED_RECT {
        rect: rect_f(rect),
        radiusX: radius,
        radiusY: radius,
    };
    // SAFETY: the brush belongs to this target and outlives the call.
    unsafe { target.DrawRoundedRectangle(&rounded, &brush, 1.5, None) };
}

fn draw(
    target: &ID2D1RenderTarget,
    format: &IDWriteTextFormat,
    text: &str,
    rect: Rect,
    rgb: [u8; 3],
) {
    draw_alpha(target, format, text, rect, rgb, 1.0);
}

/// 带透明度的文字，淡入淡出的提示用得到。
fn draw_alpha(
    target: &ID2D1RenderTarget,
    format: &IDWriteTextFormat,
    text: &str,
    rect: Rect,
    rgb: [u8; 3],
    alpha: f32,
) {
    if text.is_empty() {
        return;
    }
    let Ok(brush) = brush_alpha(target, rgb, alpha) else {
        return;
    };
    let layout = rect_f(rect);
    WIDE.with(|slot| {
        let mut chars = slot.borrow_mut();
        chars.clear();
        chars.extend(text.encode_utf16());
        // SAFETY: the buffer and layout outlive the call; the brush belongs to this target.
        unsafe {
            target.DrawText(
                &chars,
                format,
                &layout,
                &brush,
                windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    });
}

fn brush(target: &ID2D1RenderTarget, rgb: [u8; 3]) -> windows::core::Result<ID2D1SolidColorBrush> {
    brush_alpha(target, rgb, 1.0)
}

/// 取一支指定颜色的画刷，同色复用。缓存满了就整体清空，返回的画刷是引用计数的，
/// 清空不会让正在用的画刷失效。
fn brush_alpha(
    target: &ID2D1RenderTarget,
    rgb: [u8; 3],
    alpha: f32,
) -> windows::core::Result<ID2D1SolidColorBrush> {
    let step = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    let key =
        (u32::from(rgb[0]) << 24) | (u32::from(rgb[1]) << 16) | (u32::from(rgb[2]) << 8) | step;
    if let Some(found) = BRUSHES.with(|slot| {
        slot.borrow()
            .iter()
            .find(|(other, _)| *other == key)
            .map(|(_, brush)| brush.clone())
    }) {
        return Ok(found);
    }
    let color = color_f(rgb, step as f32 / 255.0);
    // SAFETY: color is a local and outlives the call.
    let brush = unsafe { target.CreateSolidColorBrush(&color, None) }?;
    BRUSHES.with(|slot| {
        let mut cache = slot.borrow_mut();
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.push((key, brush.clone()));
    });
    Ok(brush)
}

/// 画刷属于某个渲染目标，目标重建后必须丢掉旧的。
fn drop_brushes() {
    BRUSHES.with(|slot| slot.borrow_mut().clear());
}

fn rect_f(rect: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.x,
        top: rect.y,
        right: rect.x + rect.w,
        bottom: rect.y + rect.h,
    }
}

fn color_f(rgb: [u8; 3], alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(rgb[0]) / 255.0,
        g: f32::from(rgb[1]) / 255.0,
        b: f32::from(rgb[2]) / 255.0,
        a: alpha,
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        // SAFETY: the timer belongs to this window. Releasing the target before the HWND dies.
        let stopped = unsafe { KillTimer(hwnd, TIMER_ID) };
        noted_result(stopped, "停止定时器");
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.painter.reset();
                // 编辑框用的字体是 process 级的 GDI 对象，窗口没了就没人再引用它。
                if !app.font.is_invalid() {
                    // SAFETY: the font was created by this process and is not selected into anything anymore.
                    let _result = unsafe { DeleteObject(HGDIOBJ(app.font.0)) };
                }
                if !app.edit_brush.is_invalid() {
                    // SAFETY: the brush is ours and the edits are already gone.
                    let _result = unsafe { DeleteObject(HGDIOBJ(app.edit_brush.0)) };
                }
            }
        });
        // SAFETY: PostQuitMessage takes no pointers and is safe to call from a window proc.
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_CTLCOLOREDIT || msg == WM_CTLCOLORSTATIC {
        return color_edit(wparam);
    }
    if msg == WM_GETMINMAXINFO {
        // 窗口再窄，卡片就挤成一字一行、表单也会撞到设备列表，这里兜住最小尺寸。
        let info = lparam.0 as *mut MINMAXINFO;
        if !info.is_null() {
            // SAFETY: Windows passes a valid MINMAXINFO for this message on this thread.
            unsafe {
                (*info).ptMinTrackSize = POINT { x: 880, y: 640 };
            }
        }
        return LRESULT(0);
    }
    if msg == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: BeginPaint and EndPaint are paired on this HWND.
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        if !hdc.is_invalid() {
            APP.with(|slot| {
                if let Some(app) = slot.borrow_mut().as_mut() {
                    app.paint(hdc);
                }
            });
        }
        // SAFETY: ps was filled by BeginPaint for this exact WM_PAINT.
        let ended = unsafe { EndPaint(hwnd, &ps) };
        noted_bool(ended, "结束绘制");
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == RING_TIMER_ID {
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.ring_tick(hwnd);
            }
        });
        return LRESULT(0);
    }
    if msg == WM_TIMER {
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.tick();
            }
        });
        return LRESULT(0);
    }
    if msg == WM_LBUTTONUP
        || msg == WM_MOUSEMOVE
        || msg == WM_MOUSEWHEEL
        || msg == WM_SIZE
        || msg == WM_DPICHANGED
        || msg == WM_SETCURSOR
    {
        return handle_input(hwnd, msg, wparam, lparam);
    }
    // SAFETY: the message was delivered by Windows for this window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn color_edit(wparam: WPARAM) -> LRESULT {
    let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut core::ffi::c_void);
    // 这里不能借 APP：父窗口正在 paint() 里摆子编辑框，子编辑框会同步发来这条消息。
    // 颜色和画刷由 recolor_edits 提前放进 EDIT_LOOK。
    let look = EDIT_LOOK.with(|slot| *slot.borrow());
    if look.brush.is_invalid() {
        return LRESULT(0);
    }
    // SAFETY: hdc belongs to the child edit being colored. The brush is owned by App.
    unsafe {
        SetTextColor(hdc, look.text);
        SetBkColor(hdc, look.back);
    };
    LRESULT(look.brush.0 as isize)
}

fn handle_input(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_SETCURSOR {
        let hand = APP.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|app| app.hover.is_some())
        });
        if hand {
            // SAFETY: IDC_HAND is a system cursor. Failure leaves the arrow cursor.
            if let Ok(cursor) = unsafe { LoadCursorW(None, IDC_HAND) } {
                // SAFETY: the cursor is a shared system cursor.
                unsafe { windows::Win32::UI::WindowsAndMessaging::SetCursor(cursor) };
                return LRESULT(1);
            }
        }
        // SAFETY: all arguments are the unmodified WM_* parameters from the system.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    if msg == WM_SIZE || msg == WM_DPICHANGED {
        // SAFETY: a null rect invalidates the whole client area.
        let marked = unsafe { InvalidateRect(hwnd, None, false) };
        noted_bool(marked, "刷新界面");
        return LRESULT(0);
    }
    let dpi = APP.with(|slot| slot.borrow().as_ref().map(|app| app.dpi).unwrap_or(96));
    if msg == WM_MOUSEWHEEL {
        let delta = ((wparam.0 >> 16) as i16 as i32) / 120;
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                // 每页在绘制时算好自己的可滚范围，滚轮只在这个范围里走。
                app.scroll = (app.scroll - delta as f32 * 48.0).clamp(0.0, app.max_scroll.max(0.0));
                app.invalidate();
            }
        });
        return LRESULT(0);
    }
    let x = dip((lparam.0 & 0xffff) as i16 as i32, dpi);
    let y = dip(((lparam.0 >> 16) & 0xffff) as i16 as i32, dpi);
    if msg == WM_MOUSEMOVE {
        APP.with(|slot| {
            if let Some(app) = slot.borrow_mut().as_mut() {
                app.mouse = (x, y);
                let next = app.hits.iter().rposition(|(rect, _)| rect.contains(x, y));
                if next != app.hover {
                    app.hover = next;
                    // place() skips unchanged boxes, so repainting on every hover change
                    // does not move the child edits.
                    app.invalidate();
                }
            }
        });
        return LRESULT(0);
    }
    // 选图、删设备这类会弹对话框的动作先记下来，等这次可变借用结束再跑：
    // 对话框自己带消息循环，借用没释放就再进 wndproc 会撞上 RefCell already mutably borrowed。
    let pending = APP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let app = guard.as_mut()?;
        app.click(x, y);
        app.pending.take()
    });
    if let Some(pending) = pending {
        // 对话框和 ShellExecute 都会在这条线程上跑自己的消息循环，重入 wndproc 时
        // 只要 APP 还借在外面就会崩。这里把 App 整个取出来，跑完再放回去。
        let taken = APP.with(|slot| slot.borrow_mut().take());
        if let Some(mut app) = taken {
            app.run_pending(pending);
            APP.with(|slot| *slot.borrow_mut() = Some(app));
        }
    }
    LRESULT(0)
}
