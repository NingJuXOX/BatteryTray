//! Append-only diagnostic log.
//!
//! The executable is a Windows GUI subsystem binary, so `eprintln!` is
//! invisible when the user double-clicks it. [`note`] still prints to stderr
//! for redirected CLI runs, and appends the same line under the data directory.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Log file name inside the application data directory.
pub const LOG_FILE: &str = "batterytray.log";
/// Active log size that triggers a rename to `batterytray.log.1`.
const LOG_LIMIT: u64 = 256 * 1024;

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// Prints `message` and, outside unit tests, appends it to the data-directory log.
///
/// Unit tests skip the file write so `cargo test` does not touch the user's
/// `%APPDATA%`. Call [`append_line`] directly to test the file format.
pub fn note(message: &str) {
    eprintln!("{message}");
    #[cfg(not(test))]
    {
        let path = crate::config::ConfigStore::from_env()
            .directory()
            .join(LOG_FILE);
        if let Err(error) = append_line(&path, message) {
            // stderr only: calling note() again would recurse into this writer.
            eprintln!("写入诊断日志失败：{error}");
        }
    }
}

/// Appends one timestamped line, rotating the file once it reaches [`LOG_LIMIT`].
pub fn append_line(path: &Path, message: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let _guard = match LOG_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    rotate_if_needed(path)?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    // Notepad does not treat a bare LF as a line break.
    write!(file, "[{stamp}] {message}\r\n")?;
    Ok(())
}

fn rotate_if_needed(path: &Path) -> io::Result<()> {
    let len = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if len < LOG_LIMIT {
        return Ok(());
    }
    let rotated = rotated_path(path);
    if rotated.exists() {
        fs::remove_file(&rotated)?;
    }
    fs::rename(path, rotated)
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

/// Formats a diagnostic line, prints it, and appends it to the data-directory log.
#[macro_export]
macro_rules! diag {
    ($($arg:tt)*) => {{
        let message = ::std::format!($($arg)*);
        $crate::log::note(&message);
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_line_writes_and_rotates() {
        let temporary = tempfile::tempdir();
        assert!(temporary.is_ok(), "temporary directory must be created");
        let Some(temporary) = temporary.ok() else {
            return;
        };
        let path = temporary.path().join("BatteryTray").join(LOG_FILE);
        assert!(append_line(&path, "first").is_ok());
        assert!(append_line(&path, "second").is_ok());
        let text = fs::read_to_string(&path).unwrap_or_default();
        assert!(text.contains("first") && text.contains("second"), "{text}");
        assert!(text.contains('\r'), "log lines should be CRLF for Notepad");
        let big = vec![b'x'; LOG_LIMIT as usize];
        assert!(fs::write(&path, &big).is_ok());
        assert!(append_line(&path, "after-rotate").is_ok());
        let rotated = rotated_path(&path);
        assert!(rotated.is_file(), "previous log was not kept");
        let fresh = fs::read_to_string(&path).unwrap_or_default();
        assert!(fresh.contains("after-rotate"), "{fresh}");
        assert!(
            !fresh.contains("xxxx"),
            "rotated bytes stayed in the active log"
        );
    }
}
