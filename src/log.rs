//! Append-only diagnostic log.
//!
//! The executable is a Windows GUI subsystem binary, so `eprintln!` is
//! invisible when the user double-clicks it. [`note`] still prints to stderr
//! for redirected CLI runs, and appends the same line under the data directory.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Log file name inside the application data directory.
pub const LOG_FILE: &str = "batterytray.log";
/// Active log size that triggers a rename to `batterytray.log.1`.
const LOG_LIMIT: u64 = 256 * 1024;

/// The active file is kept open between lines. Diagnostics arrive in bursts
/// (one per failed device read), and reopening the path each time cost a
/// directory walk plus two syscalls per line.
struct Sink {
    path: PathBuf,
    file: File,
}

static LOG_LOCK: Mutex<Option<Sink>> = Mutex::new(None);
/// Resolved log path, so the 70 `diag!` call sites do not re-read the
/// environment and rebuild the same path on every line.
#[cfg(not(test))]
static LOG_PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Prints `message` and, outside unit tests, appends it to the data-directory log.
///
/// Unit tests skip the file write so `cargo test` does not touch the user's
/// `%APPDATA%`. Call [`append_line`] directly to test the file format.
pub fn note(message: &str) {
    eprintln!("{message}");
    #[cfg(not(test))]
    {
        let path = LOG_PATH.get_or_init(|| {
            crate::config::ConfigStore::from_env()
                .directory()
                .join(LOG_FILE)
        });
        if let Err(error) = append_line(path, message) {
            // stderr only: calling note() again would recurse into this writer.
            eprintln!("写入诊断日志失败：{error}");
        }
    }
}

/// Appends one timestamped line, rotating the file once it reaches [`LOG_LIMIT`].
pub fn append_line(path: &Path, message: &str) -> io::Result<()> {
    let mut state = match LOG_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let reopen = match state.as_ref() {
        Some(sink) => sink.path != path,
        None => true,
    };
    if reopen {
        *state = None;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        *state = Some(Sink {
            path: path.to_path_buf(),
            file,
        });
    }
    let Some(sink) = state.as_mut() else {
        return Ok(());
    };
    // fstat on the open handle: no path lookup, and it still notices another
    // writer truncating or growing the file behind our back.
    if sink.file.metadata()?.len() >= LOG_LIMIT {
        *state = None;
        rotate(path)?;
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        *state = Some(Sink {
            path: path.to_path_buf(),
            file,
        });
    }
    let Some(sink) = state.as_mut() else {
        return Ok(());
    };
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    // Notepad does not treat a bare LF as a line break.
    write!(sink.file, "[{stamp}] {message}\r\n")?;
    Ok(())
}

fn rotate(path: &Path) -> io::Result<()> {
    let rotated = rotated_path(path);
    if rotated.exists() {
        fs::remove_file(&rotated)?;
    }
    match fs::metadata(path) {
        Ok(_) => fs::rename(path, rotated),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

/// Formats a diagnostic line, prints it, and appends it to the data-directory
/// log. `diag!` marks routine lines; `diag_warn!` marks anomalies that are
/// handled; `diag_err!` marks failures. The tag is part of the line so the log
/// stays readable at a glance.
#[macro_export]
macro_rules! diag {
    ($($arg:tt)*) => {{
        let message = ::std::format!("[正常] {}", ::std::format!($($arg)*));
        $crate::log::note(&message);
    }};
}

#[macro_export]
macro_rules! diag_warn {
    ($($arg:tt)*) => {{
        let message = ::std::format!("[警告] {}", ::std::format!($($arg)*));
        $crate::log::note(&message);
    }};
}

#[macro_export]
macro_rules! diag_err {
    ($($arg:tt)*) => {{
        let message = ::std::format!("[报错] {}", ::std::format!($($arg)*));
        $crate::log::note(&message);
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_line_writes_and_rotates() {
        let temporary = crate::test_support::temp_dir();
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

    #[test]
    fn a_second_path_reopens_the_sink() {
        let first = crate::test_support::temp_dir();
        let second = crate::test_support::temp_dir();
        assert!(first.is_ok() && second.is_ok(), "temporary directories");
        let (Ok(first), Ok(second)) = (first, second) else {
            return;
        };
        let a = first.path().join(LOG_FILE);
        let b = second.path().join(LOG_FILE);
        assert!(append_line(&a, "one").is_ok());
        assert!(append_line(&b, "two").is_ok());
        let left = fs::read_to_string(&a).unwrap_or_default();
        let right = fs::read_to_string(&b).unwrap_or_default();
        assert!(left.contains("one") && !left.contains("two"), "{left}");
        assert!(right.contains("two") && !right.contains("one"), "{right}");
    }
}
