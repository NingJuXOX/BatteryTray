#![windows_subsystem = "windows"]

fn main() {
    if let Err(error) = battery_tray_ui::run() {
        battery_tray_ui::show_error(&error);
    }
}
