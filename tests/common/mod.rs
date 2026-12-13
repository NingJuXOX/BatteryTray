//! Throwaway directories for the integration test binary.
//!
//! Some build machines run test binaries at low integrity, where the system
//! temp directory rejects writes. Try the platform temp directory first and
//! fall back to a directory inside `target/` next to the test binary, so the
//! tests keep exercising real file IO instead of being skipped.

use std::io;
use std::path::PathBuf;

/// Candidate parents for a temporary directory, most preferred first.
fn bases() -> Vec<PathBuf> {
    let mut bases = vec![std::env::temp_dir()];
    if let Ok(executable) = std::env::current_exe() {
        bases.extend(
            executable
                .ancestors()
                .skip(1)
                .map(|current| current.join("test-tmp")),
        );
    }
    if let Ok(current) = std::env::current_dir() {
        bases.push(current.join("target").join("test-tmp"));
        bases.push(current.join(".tmp").join("test-tmp"));
    }
    bases
}

/// Creates a throwaway directory, trying every candidate parent in turn.
pub fn temp_dir() -> io::Result<tempfile::TempDir> {
    let mut failures = Vec::new();
    for base in bases() {
        let prepared = std::fs::create_dir_all(&base).and_then(|()| {
            tempfile::Builder::new()
                .prefix("battery-tray-")
                .tempdir_in(&base)
        });
        match prepared {
            Ok(directory) => return Ok(directory),
            Err(error) => failures.push(format!("{}: {error}", base.display())),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "no writable temporary directory ({} candidates tried: {})",
            failures.len(),
            failures.join("; ")
        ),
    ))
}
