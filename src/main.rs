#![windows_subsystem = "windows"]

fn main() {
    if let Err(error) = battery_tray::platform::gui::run() {
        // stderr is invisible on double-click. The dialog and the log file are
        // what the user can actually open afterwards.
        let detail = error.to_string();
        battery_tray::diag_err!("电量托盘启动失败：{detail}");
        battery_tray::platform::gui::show_error(
            "电量托盘启动失败",
            &format!("{detail}\n\n详情已写入 %APPDATA%\\BatteryTray\\batterytray.log"),
        );
    }
}
