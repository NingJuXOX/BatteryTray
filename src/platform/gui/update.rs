//! Integrity checks for the in-app updater.
//!
//! The release API is the trust anchor: an installer is only offered when the
//! response carries both an exact byte size and a `sha256:` digest. Mirrors may
//! transport the same bytes, but they never get to define what is trusted.

use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::Path;

const DOWNLOAD_PREFIX: &str = "https://github.com/NingJuXOX/BatteryTray/releases/download/";

/// Parses GitHub's `sha256:<64 hex digits>` asset digest.
pub(crate) fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let hex = text.strip_prefix("sha256:")?;
    if hex.len() != 64 {
        return None;
    }
    let mut digest = [0u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(digest)
}

fn digest_text(digest: &[u8; 32]) -> String {
    let hex = digest.iter().map(|byte| format!("{byte:02x}")).collect::<Vec<_>>().join("");
    format!("sha256:{hex}")
}

/// Only canonical GitHub release downloads are attempted in-app.
pub(crate) fn trusted_download_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(DOWNLOAD_PREFIX) else {
        return false;
    };
    !rest.is_empty() && !rest.contains("..") && !rest.chars().any(|ch| ch.is_control() || ch.is_whitespace())
}

/// Returns the version path segment only when it is safe as a file-name part.
pub(crate) fn safe_version(tag: &str) -> Option<String> {
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let valid_chars = version
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'));
    let valid_edges = version.chars().next().is_some_and(|ch| ch.is_ascii_alphanumeric())
        && version.chars().last().is_some_and(|ch| ch.is_ascii_alphanumeric());
    (valid_chars && valid_edges && version.len() <= 64 && !version.contains("..")).then(|| version.to_owned())
}

fn hash_file(path: &Path) -> Option<[u8; 32]> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(_) => return None,
        }
    }
    hasher.finalize().as_slice().try_into().ok()
}

/// Checks the exact size first so a truncated or padded file never reaches the
/// digest comparison. Called after download and again before the swap script.
pub(crate) fn verify_file(path: &Path, expected_size: u64, expected_digest: &[u8; 32]) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() == expected_size)
        && hash_file(path).is_some_and(|actual| actual == *expected_digest)
}

fn installer(target: &Path, staged: &Path, size: u64, digest: &[u8; 32], entry: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = std::process::Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!("{}\n{entry}", include_str!("install-update.ps1")))
        .env("BT_TARGET", target)
        .env("BT_PID", std::process::id().to_string())
        .env("BT_STAGED", staged)
        .env("BT_SIZE", size.to_string())
        .env("BT_HASH", digest_text(digest).trim_start_matches("sha256:"))
        .creation_flags(CREATE_NO_WINDOW);
    command
}

/// Verify the staged bytes again before asking a separate process to swap the
/// executable. The panel exits only once the installer has started.
pub(super) fn start_install(staged: &Path, size: u64, digest: &[u8; 32]) -> Result<(), String> {
    if !verify_file(staged, size, digest) {
        let _removed = std::fs::remove_file(staged);
        return Err("更新包校验失败，已取消安装。".into());
    }
    let current = std::env::current_exe().map_err(|_| "无法定位当前程序，更新未安装。")?;
    installer(&current, staged, size, digest, "Start-BatteryTrayUpdate")
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("无法启动更新程序：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn digest_round_trips_and_rejects_malformed_input() {
        let digest = parse_sha256(ABC).unwrap_or_default();
        assert_ne!(digest, [0u8; 32], "valid fixture digest was rejected");
        assert_eq!(digest_text(&digest), ABC);
        assert!(parse_sha256("").is_none());
        assert!(parse_sha256(&ABC.replace("sha256:", "md5:")).is_none());
        assert!(parse_sha256(&ABC[..ABC.len() - 1]).is_none());
        assert!(parse_sha256(&ABC.replace('a', "z")).is_none());
    }

    #[test]
    fn verification_requires_exact_size_and_digest() {
        let Ok(temp) = tempfile::tempdir() else {
            return;
        };
        let path = temp.path().join("asset.exe");
        assert!(std::fs::write(&path, b"abc").is_ok(), "write fixture file");
        let digest = parse_sha256(ABC).unwrap_or_default();
        assert!(verify_file(&path, 3, &digest));
        assert!(!verify_file(&path, 4, &digest), "padded/truncated size must fail");
        let mut wrong = digest;
        wrong[0] ^= 1;
        assert!(!verify_file(&path, 3, &wrong), "one changed digest bit must fail");
    }

    // Exercise the embedded installer against data files. Only the two
    // lifecycle callbacks are simulated. No processes are stopped or launched by them.
    #[test]
    fn installer_replaces_or_restores_the_previous_file() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("测试 & tray.bin");
        let staged = dir.path().join("staged.bin");
        let digest = parse_sha256(ABC).unwrap_or_default();
        for scenario in ["success", "failed-start", "locked", "bad-copy"] {
            std::fs::write(&target, b"old")?;
            std::fs::write(&staged, if scenario == "bad-copy" { b"bad" } else { b"abc" })?;
            let output = installer(
                &target,
                &staged,
                3,
                &digest,
                r#"
                $ErrorActionPreference = 'Stop'
                [Console]::OutputEncoding = [Text.Encoding]::UTF8
                $log = [Collections.Generic.List[string]]::new()
                if ($env:SCENARIO -eq 'locked') { $lock = [IO.File]::Open($env:BT_TARGET, 'Open', 'Read', 'Read') }
                try {
                    Install-BatteryTrayUpdate -Attempts 1 -StopTray { $log.Add('stop') } -StartTray {
                        $content = [IO.File]::ReadAllText($env:BT_TARGET)
                        $log.Add($content)
                        if ($env:SCENARIO -eq 'failed-start' -and $content -eq 'abc') { throw 'simulated startup failure' }
                    }
                } catch {
                    [Console]::Error.WriteLine($_.Exception.Message + $_.ScriptStackTrace)
                    $log.Add('error')
                }
                finally { if ($lock) { $lock.Dispose() } }
                $log -join ','
            "#,
            )
            .env("SCENARIO", scenario)
            .output()?;
            let expected = match scenario {
                "success" => "stop,abc",
                "failed-start" => "stop,abc,old,error",
                "locked" => "stop,old,error",
                _ => "error",
            };
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                expected,
                "{scenario} {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(std::fs::read(&target)?, if scenario == "success" { b"abc" } else { b"old" });
            assert_eq!(std::fs::read_dir(dir.path())?.count(), if scenario == "success" { 1 } else { 2 });
        }
        Ok(())
    }

    #[test]
    fn version_and_url_are_allowlisted() {
        assert_eq!(safe_version("v0.8.0").as_deref(), Some("0.8.0"));
        assert_eq!(safe_version("0.8.0-rc.1").as_deref(), Some("0.8.0-rc.1"));
        for bad in ["", "v", "..", "v1/../../x", "v1.0 x", "v1.0\\x", ".hidden", "v中文"] {
            assert!(safe_version(bad).is_none(), "accepted unsafe tag {bad:?}");
        }
        assert!(trusted_download_url(
            "https://github.com/NingJuXOX/BatteryTray/releases/download/v0.8.0/BatteryTray-0.8.0-x64.exe"
        ));
        assert!(!trusted_download_url("https://kkgithub.com/NingJuXOX/BatteryTray/releases/download/v0.8.0/a.exe"));
        assert!(!trusted_download_url("https://github.com/NingJuXOX/BatteryTray/releases/download/../../evil.exe"));
        assert!(!trusted_download_url("https://github.com.evil/NingJuXOX/BatteryTray/releases/download/v0.8.0/a.exe"));
    }
}
