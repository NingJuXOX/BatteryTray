//! Embeds the application icon into the executable's resource section.
//!
//! Without this the binary carries no icon at all, and Explorer, the taskbar
//! and Alt-Tab all fall back to the generic Windows application glyph. The
//! resource compiler is discovered by `winresource` (windres on the GNU
//! toolchain, rc.exe on MSVC), so the same build works in CI.

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }

    println!("cargo:rerun-if-changed=assets/app.ico");

    #[cfg(not(windows))]
    if let Err(error) = windres_icon() {
        println!("cargo:warning=无法嵌入应用图标：{error}");
    }
    #[cfg(windows)]
    embed_resource();
}

#[cfg(windows)]
fn embed_resource() {
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/app.ico");
    resource.set("FileDescription", "BatteryTray");
    resource.set("ProductName", "BatteryTray");
    resource.set("OriginalFilename", "battery-tray.exe");

    if let Err(error) = resource.compile() {
        // Hosts without a resource compiler still get the icon: compile the
        // same resource with windres (GNU toolchain) and hand the .res file
        // to the linker directly. Version metadata is lost in this path; the
        // icon is what matters.
        if windres_icon().is_err() {
            println!("cargo:warning=无法嵌入应用图标：{error}");
        }
    }
}

/// Compiles `assets/app.ico` with windres and tells the linker to embed the
/// resulting .res. Honours `WINDRES` as the binary path, else PATH lookup.
fn windres_icon() -> Result<(), String> {
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "windres".to_string());
    let ico = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/app.ico");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").map_err(|error| error.to_string())?);
    let rc = out_dir.join("batterytray.rc");
    let res = out_dir.join("batterytray.res");
    std::fs::write(&rc, format!("1 ICON \"{}\"\n", ico.display())).map_err(|e| e.to_string())?;
    let status = std::process::Command::new(&windres)
        .args(["-O", "coff", "-i"])
        .arg(&rc)
        .args(["-o"])
        .arg(&res)
        .output()
        .map_err(|e| format!("windres spawn failed: {e}"))?;
    if !status.status.success() {
        return Err(format!("windres failed: {}", String::from_utf8_lossy(&status.stderr)));
    }
    println!("cargo:rustc-link-arg={}", res.display());
    Ok(())
}
