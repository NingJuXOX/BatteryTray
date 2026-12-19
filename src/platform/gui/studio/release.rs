//! Release discovery, download verification and staging updates.
use super::{Effect, Outcome, UpdateInfo};
use crate::platform::gui::update;
use serde_json::Value;
use std::fs;
use std::path::Path;

pub(super) fn update_result() -> Outcome {
    let current = env!("CARGO_PKG_VERSION");
    let LatestRelease { tag, asset, body } = fetch_latest_release().ok_or("检查更新失败：没读到 release 信息（检查网络）。")?;
    if version_tuple(tag.trim_start_matches('v')) <= version_tuple(current) {
        return Ok(Effect::Update(UpdateInfo { hint: format!("已是最新版本 {current}。"), ..Default::default() }));
    }
    // Feed-only releases have no verified asset and stay manual.
    let asset = asset.filter(|_| update::safe_version(&tag).is_some());
    let mut hint = format!("发现新版本 {tag}，当前 {current}。");
    if asset.is_none() {
        hint.push_str("此版本没有可验证的安装包摘要，请在发行页面手动下载。");
    }
    Ok(Effect::Update(UpdateInfo { hint, tag, body, asset }))
}

/// Downloads the canonical asset. `--speed-limit/--speed-time` abort the
/// transfer when it crawls below 20 KiB/s for 15 s, so a stalled transfer is
/// abandoned instead of stalling for the whole max-time budget.
fn download_asset(url: &str, path_text: &str) -> bool {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("curl.exe")
        .args([
            "-L",
            "-s",
            "--fail",
            "--max-time",
            "300",
            "--speed-limit",
            "20480",
            "--speed-time",
            "15",
            "-o",
            path_text,
            url,
        ])
        .creation_flags(NO_WINDOW)
        .output();
    let Ok(output) = output else {
        return false;
    };
    output.status.success()
}

fn discard_staged(path: &Path) {
    let _removed_file = fs::remove_file(path);
    if let Some(parent) = path.parent() {
        let _removed_dir = fs::remove_dir(parent);
    }
}

pub(super) fn download_update_result(tag: &str, asset: ReleaseAsset) -> Outcome {
    let ReleaseAsset { url, digest, size } = asset;
    let version = update::safe_version(tag).ok_or("更新失败：版本号格式无效。")?;
    if !update::trusted_download_url(&url) || size == 0 {
        return Err("更新失败：下载来源或文件大小无效。".into());
    }
    let directory = std::env::temp_dir().join(format!("BatteryTray-update-{version}-{}", std::process::id()));
    fs::create_dir_all(&directory).map_err(|error| format!("无法创建更新暂存目录：{error}"))?;
    let path = directory.join(format!("BatteryTray-{version}-x64.exe"));
    let _removed_file = fs::remove_file(&path);
    let path_text = path.display().to_string();
    if !download_asset(&url, &path_text) {
        discard_staged(&path);
        return Err("下载新版本失败：请检查网络后重试。".into());
    }
    if !update::verify_file(&path, size, &digest) {
        discard_staged(&path);
        return Err("下载新版本失败：文件大小或 SHA-256 校验不符，已丢弃下载内容。".into());
    }
    Ok(Effect::Downloaded { path: path_text, digest, size })
}

pub(super) fn version_tuple(text: &str) -> (u64, u64, u64) {
    let mut parts = [0u64; 3];
    for (index, item) in text.split('.').take(3).enumerate() {
        parts[index] = item.trim().parse::<u64>().unwrap_or(0);
    }
    (parts[0], parts[1], parts[2])
}

/// Tries the REST API first; when it is rate-limited or unreachable the
/// tags feed on github.com (not behind the API rate limit) answers instead.
struct LatestRelease {
    tag: String,
    asset: Option<ReleaseAsset>,
    body: String,
}

#[derive(Debug, Clone)]
pub(crate) struct ReleaseAsset {
    pub(super) url: String,
    digest: [u8; 32],
    pub(super) size: u64,
}

fn valid_release_asset(asset: &Value) -> Option<ReleaseAsset> {
    let url = asset.get("browser_download_url")?.as_str()?;
    if !update::trusted_download_url(url) {
        return None;
    }
    let digest = update::parse_sha256(asset.get("digest")?.as_str()?)?;
    let size = asset.get("size")?.as_u64()?;
    (size > 0).then(|| ReleaseAsset { url: url.to_owned(), digest, size })
}

pub(super) fn release_asset(value: &Value, tag: &str) -> Option<ReleaseAsset> {
    let wanted = format!("BatteryTray-{}-x64.exe", tag.trim_start_matches('v'));
    let assets = value.get("assets")?.as_array()?;
    let exact = assets.iter().filter(|asset| {
        asset
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| name.eq_ignore_ascii_case(&wanted))
    });
    if let Some(found) = exact.filter_map(valid_release_asset).next() {
        return Some(found);
    }
    assets.iter().find_map(|asset| {
        let exe = asset
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| name.to_ascii_lowercase().ends_with(".exe"));
        exe.then(|| valid_release_asset(asset)).flatten()
    })
}

fn fetch_latest_release() -> Option<LatestRelease> {
    let api = curl_output("https://api.github.com/repos/NingJuXOX/BatteryTray/releases/latest");
    if let Some(value) = api.and_then(|body| serde_json::from_str::<Value>(&body).ok()) {
        if let Some(tag) = value.get("tag_name").and_then(Value::as_str) {
            let asset = release_asset(&value, tag);
            let body = value.get("body").and_then(Value::as_str).unwrap_or_default().to_owned();
            return Some(LatestRelease { tag: tag.to_owned(), asset, body });
        }
    }
    for base in ["https://github.com", "https://kkgithub.com", "https://githubfast.com"] {
        let Some(feed) = curl_output(&format!("{base}/NingJuXOX/BatteryTray/tags.atom")) else {
            continue;
        };
        if let Some(title) = feed_tag(&feed) {
            return Some(LatestRelease { tag: title, asset: None, body: String::new() });
        }
    }
    None
}

/// Reads the first entry title from a tags feed; titles read like
/// "BatteryTray v0.7.0", so the tag is the last word.
fn feed_tag(feed: &str) -> Option<String> {
    let start = feed.find("<entry>")? + "<entry>".len();
    let title_start = feed[start..].find("<title>")? + "<title>".len();
    let title_end = feed[title_start..].find("</title>")?;
    let title = feed[title_start..title_start + title_end]
        .trim()
        .rsplit_once(' ')
        .map(|(_, tail)| tail)
        .unwrap_or_default()
        .to_owned();
    if title.is_empty() {
        None
    } else {
        Some(title)
    }
}

fn curl_output(url: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("curl.exe")
        .args(["-s", "--max-time", "8", url])
        .creation_flags(NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}
