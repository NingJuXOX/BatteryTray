//! Windows shell/system integration: shortcuts, startup-folder autostart,
//! known folders, opening URLs, focusing existing windows, and desktop shortcut
//! installation.
//!
//! Not the UI shell: panel pages live in `platform::gui::shell`.
use crate::error::{BatteryTrayError, Result};
use crate::platform::wide;
use std::fs;
use std::path::{Path, PathBuf};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, RRF_RT_ANY,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Startup, IShellLinkW, SHGetKnownFolderPath, ShellExecuteW, ShellLink, KF_FLAG_DEFAULT,
    SLGP_RAWPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOWNORMAL};

/// Application display name used for this build's shortcuts.
///
/// The Rust build uses its own namespace so installing it never overwrites or
/// removes entries created by the Python version.
pub const APP_NAME: &str = "电量托盘 Rust";
/// Name owned by the original Python build; only cleared when turning autostart off.
const LEGACY_APP_NAME: &str = "电量托盘";
/// Panel window title shared with the Python version.
pub const PANEL_TITLE: &str = "电量托盘 · 简洁面板";
/// Repository shown in the about window.
pub const PROJECT_URL: &str = "https://github.com/NingJuXOX/BatteryTray";

struct ComApartment;

impl ComApartment {
    fn initialize() -> Result<Self> {
        // SAFETY: initializes COM on the calling GUI/CLI thread; no pointers are retained.
        let status = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if status.is_err() {
            return Err(BatteryTrayError::Shell(format!("COM 初始化失败：{status}")));
        }
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: balances the successful CoInitializeEx on this same thread.
        unsafe { CoUninitialize() };
    }
}

/// Opens an absolute URL with the user's default browser.
pub fn open_url(url: &str) -> Result<()> {
    let url = wide(url);
    // SAFETY: `url` is NUL terminated and stays alive for the whole call; no
    // window owns the navigation, so the shell hands it to the default
    // browser and returns immediately.
    let result =
        unsafe { ShellExecuteW(None, PCWSTR::null(), PCWSTR(url.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    // ShellExecuteW reports values above 32 on success.
    if result.0 as isize <= 32 {
        return Err(BatteryTrayError::Shell(format!("无法打开链接（ShellExecuteW 返回 {}）", result.0 as isize)));
    }
    Ok(())
}

/// Restores and focuses a top-level window with an exact title.
pub fn focus_window(title: &str) -> bool {
    let title = wide(title);
    // SAFETY: title is NUL terminated and FindWindowW returns a borrowed HWND.
    let window = unsafe { FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) };
    let Ok(window) = window else { return false };
    if window.0.is_null() {
        return false;
    }
    // SAFETY: `window` is a live top-level HWND from FindWindowW.
    unsafe {
        let _previous = ShowWindow(window, SW_RESTORE);
        let _focused = SetForegroundWindow(window);
    }
    true
}

/// Resolves a Windows known folder with an environment fallback.
pub fn known_folder(name: &str) -> Result<PathBuf> {
    let (id, fallback) = match name.to_lowercase().replace([' ', '_', '-'], "").as_str() {
        "desktop" | "desktopdirectory" | "桌面" => {
            (&FOLDERID_Desktop, std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("Desktop")))
        }
        "startup" | "startupfolder" | "启动" => (
            &FOLDERID_Startup,
            std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup")),
        ),
        _ => return Err(BatteryTrayError::Invalid(format!("不支持的已知文件夹：{name}"))),
    };
    // SAFETY: IDs are static Win32 constants and no user token is supplied.
    match unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) } {
        Ok(raw) => {
            // SAFETY: raw is a CoTaskMemAlloc string returned by the shell.
            let path = unsafe { raw.to_string() }.map(PathBuf::from);
            // SAFETY: frees the shell allocation exactly once after copying it.
            unsafe { CoTaskMemFree(Some(raw.0.cast())) };
            if let Ok(path) = path {
                return Ok(path);
            }
            fallback.ok_or_else(|| BatteryTrayError::Shell(format!("无法获取已知文件夹：{name}")))
        }
        Err(_) => fallback.ok_or_else(|| BatteryTrayError::Shell(format!("无法获取已知文件夹：{name}"))),
    }
}

/// Creates or replaces a Windows `.lnk` shortcut.
pub fn create_shortcut(link_path: &Path, target: &Path, arguments: &str, working_dir: &Path, description: &str) -> Result<()> {
    if link_path.as_os_str().is_empty() || target.as_os_str().is_empty() {
        return Err(BatteryTrayError::Invalid("快捷方式路径和目标不能为空".to_owned()));
    }
    if let Some(parent) = link_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _com = ComApartment::initialize()?;
    // SAFETY: COM is initialized on this thread and ShellLink is a documented coclass.
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
        .map_err(|error| BatteryTrayError::Shell(format!("创建 ShellLink 失败：{error}")))?;
    let target_wide = wide(target.to_string_lossy());
    let arguments_wide = wide(arguments);
    let working_wide = wide(working_dir.to_string_lossy());
    let description_wide = wide(description);
    // SAFETY: all UTF-16 buffers are NUL terminated and remain alive for each call.
    unsafe {
        link.SetPath(PCWSTR(target_wide.as_ptr()))?;
        link.SetArguments(PCWSTR(arguments_wide.as_ptr()))?;
        link.SetWorkingDirectory(PCWSTR(working_wide.as_ptr()))?;
        link.SetDescription(PCWSTR(description_wide.as_ptr()))?;
    }
    let persist: IPersistFile = link.cast()?;
    let link_wide = wide(link_path.to_string_lossy());
    // SAFETY: the path buffer is live and `true` requests the documented save behavior.
    unsafe { persist.Save(PCWSTR(link_wide.as_ptr()), true) }?;
    Ok(())
}

/// Shortcut properties read back from a `.lnk` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutInfo {
    /// Target executable or file.
    pub target: PathBuf,
    /// Raw argument string.
    pub arguments: String,
    /// Working directory.
    pub working_dir: PathBuf,
    /// Description text.
    pub description: String,
}

/// Reads a shortcut, returning `None` for missing or invalid files.
pub fn read_shortcut(link_path: &Path) -> Option<ShortcutInfo> {
    if !link_path.is_file() {
        return None;
    }
    (|| -> Result<ShortcutInfo> {
        let _com = ComApartment::initialize()?;
        // SAFETY: COM is initialized and the object is created on this thread.
        let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
        let persist: IPersistFile = link.cast()?;
        let path_wide = wide(link_path.to_string_lossy());
        // SAFETY: path remains alive; STGM_READ requests read-only loading.
        unsafe { persist.Load(PCWSTR(path_wide.as_ptr()), STGM_READ) }?;
        let mut target = [0_u16; 1024];
        let mut arguments = [0_u16; 1024];
        let mut working = [0_u16; 1024];
        let mut description = [0_u16; 1024];
        // SAFETY: each mutable UTF-16 slice has the capacity supplied by Rust's API;
        // a null WIN32_FIND_DATAW pointer is explicitly supported by GetPath.
        unsafe {
            link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
            link.GetArguments(&mut arguments)?;
            link.GetWorkingDirectory(&mut working)?;
            link.GetDescription(&mut description)?;
        }
        fn text(buffer: &[u16]) -> String {
            let length = buffer.iter().position(|item| *item == 0).unwrap_or(buffer.len());
            String::from_utf16_lossy(&buffer[..length])
        }
        Ok(ShortcutInfo {
            target: PathBuf::from(text(&target)),
            arguments: text(&arguments),
            working_dir: PathBuf::from(text(&working)),
            description: text(&description),
        })
    })()
    .ok()
}

/// Real startup-shortcut state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutostartState {
    /// Matching shortcut exists and is enabled.
    Enabled,
    /// Shortcut is absent or disabled in Task Manager.
    Disabled,
    /// Shortcut exists but its target or arguments differ.
    Mismatch,
}

const STARTUP_APPROVED_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\StartupFolder";

fn startup_approved(name: &str) -> bool {
    let subkey = wide(STARTUP_APPROVED_KEY);
    let value_name = wide(format!("{name}.lnk"));
    let mut data = [0u8; 64];
    let mut size = data.len() as u32;
    // SAFETY: `subkey` and `value_name` are NUL-terminated UTF-16 buffers that
    // live for the call, and `data` has capacity `size`.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_ANY,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.is_ok() && size > 0 {
        data[0] != 0x02
    } else {
        true
    }
}

fn clear_startup_approved(name: &str) {
    let subkey = wide(STARTUP_APPROVED_KEY);
    let value_name = wide(format!("{name}.lnk"));
    let mut key = HKEY::default();
    // SAFETY: `subkey` is NUL-terminated and `key` is a valid local output slot.
    let open = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), 0, KEY_SET_VALUE, &mut key) };
    if open.is_err() {
        return;
    }
    // SAFETY: `key` was successfully opened above and `value_name` is NUL-terminated.
    let deleted = unsafe { RegDeleteValueW(key, PCWSTR(value_name.as_ptr())) };
    // SAFETY: closes the registry key handle opened above exactly once.
    let _closed = unsafe { RegCloseKey(key) };
    if deleted.is_err() && deleted != ERROR_FILE_NOT_FOUND {
        crate::diag_err!("清除启动项状态失败：Win32 {}", deleted.0);
    }
}

/// Returns the startup shortcut path.
pub fn startup_shortcut_path() -> Result<PathBuf> {
    Ok(known_folder("startup")?.join(format!("{APP_NAME}.lnk")))
}

/// Returns the GUI executable, preferring the sibling `battery-tray.exe` when
/// installation is launched from the console CLI binary.
pub fn tray_executable() -> Result<PathBuf> {
    let current = std::env::current_exe()?;
    if let Some(parent) = current.parent() {
        let gui = parent.join("battery-tray.exe");
        if gui.is_file() {
            return Ok(gui);
        }
    }
    Ok(current)
}

/// Returns the GUI executable and empty tray arguments.
pub fn current_tray_target() -> Result<(PathBuf, String, PathBuf)> {
    let executable = tray_executable()?;
    let working = executable.parent().unwrap_or(Path::new(".")).to_path_buf();
    Ok((executable, String::new(), working))
}

/// Reads startup state without changing it.
pub fn autostart_state() -> AutostartState {
    let Ok(path) = startup_shortcut_path() else {
        return AutostartState::Disabled;
    };
    if !path.is_file() {
        return AutostartState::Disabled;
    }
    if !startup_approved(APP_NAME) {
        return AutostartState::Disabled;
    }
    let Ok((target, arguments, _)) = current_tray_target() else {
        return AutostartState::Mismatch;
    };
    match read_shortcut(&path) {
        Some(info) if paths_equal(&info.target, &target) && info.arguments.trim().eq_ignore_ascii_case(arguments.trim()) => {
            AutostartState::Enabled
        }
        _ => AutostartState::Mismatch,
    }
}

/// Enables or disables autostart only after an explicit user action.
pub fn set_autostart(enabled: bool) -> Result<String> {
    let path = startup_shortcut_path()?;
    let (target, arguments, working) = current_tray_target()?;
    if enabled {
        create_shortcut(&path, &target, &arguments, &working, "电量托盘 Rust 开机自启")?;
        clear_startup_approved(APP_NAME);
        if autostart_state() != AutostartState::Enabled {
            return Err(BatteryTrayError::Shell("开机自启快捷方式已写入，但内容校验不一致".to_owned()));
        }
        Ok("已启用开机自启".to_owned())
    } else {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        // The Python build left its own startup shortcut. Leaving it would
        // keep launching a tray after the user turned autostart off.
        if let Ok(startup) = known_folder("startup") {
            let legacy = startup.join(format!("{LEGACY_APP_NAME}.lnk"));
            match fs::remove_file(&legacy) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        clear_startup_approved(APP_NAME);
        clear_startup_approved(LEGACY_APP_NAME);
        Ok("已关闭开机自启".to_owned())
    }
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    if left.as_os_str().is_empty() || right.as_os_str().is_empty() {
        return false;
    }
    left.to_string_lossy().eq_ignore_ascii_case(&right.to_string_lossy())
        || match (fs::canonicalize(left), fs::canonicalize(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
}

/// Creates or replaces one desktop shortcut for the GUI executable without
/// touching startup entries or any other desktop items.
pub fn install_desktop_shortcut(name: &str) -> Result<PathBuf> {
    if name.trim().is_empty() {
        return Err(BatteryTrayError::Invalid("快捷方式名称不能为空".to_owned()));
    }
    let desktop = known_folder("desktop")?;
    let link = desktop.join(format!("{}.lnk", name.trim()));
    let executable = tray_executable()?;
    let working = executable.parent().unwrap_or(Path::new("."));
    create_shortcut(&link, &executable, "", working, "电量托盘（Rust 原生版）")?;
    let verified = read_shortcut(&link).is_some_and(|info| paths_equal(&info.target, &executable));
    if !verified {
        return Err(BatteryTrayError::Shell("桌面快捷方式已写入，但回读校验失败".to_owned()));
    }
    Ok(link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_names_do_not_collide_with_python_build() {
        assert_ne!(APP_NAME, LEGACY_APP_NAME);
        if let Ok(path) = startup_shortcut_path() {
            assert_eq!(path.file_name().and_then(|name| name.to_str()), Some("电量托盘 Rust.lnk"));
        }
    }
}
