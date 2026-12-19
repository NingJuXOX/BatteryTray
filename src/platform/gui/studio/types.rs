//! Types crossing the window/business boundary.
//!
//! The session still serializes legacy state internally while its operations are
//! migrated; the window receives these values, never a dynamic JSON tree.

use serde::Deserialize;
use std::collections::HashMap;

fn yes() -> bool {
    true
}

/// One device profile as the panel needs to display it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct ProfileState {
    pub key: String,
    pub name: String,
    pub icon: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "yes")]
    pub show_in_tray: bool,
    pub icon_path: String,
    pub tray_icon: String,
    pub tray_icon_path: String,
    pub protocol_json: String,
}

impl Default for ProfileState {
    fn default() -> Self {
        Self {
            key: String::new(),
            name: String::new(),
            icon: String::new(),
            enabled: true,
            show_in_tray: true,
            icon_path: String::new(),
            tray_icon: String::new(),
            tray_icon_path: String::new(),
            protocol_json: String::new(),
        }
    }
}

/// Last published reading for one profile key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct ReadingState {
    pub key: String,
    pub status: String,
    pub percent: Option<u8>,
}

/// A complete snapshot of what the panel renders and polls.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct PanelState {
    pub summary: String,
    pub version: String,
    pub interval: u64,
    #[serde(rename = "low_percent")]
    pub low: u64,
    pub autostart: String,
    #[serde(default = "yes")]
    pub notify: bool,
    /// Only configured per-device overrides; null and missing both mean `{}`.
    pub notify_devices: Option<HashMap<String, bool>>,
    pub sequence: u64,
    pub published_ms: i64,
    pub stale: bool,
    pub profiles: Vec<ProfileState>,
    pub readings: Vec<ReadingState>,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            summary: String::new(),
            version: String::new(),
            interval: 0,
            low: 0,
            autostart: String::new(),
            notify: true,
            notify_devices: None,
            sequence: 0,
            published_ms: 0,
            stale: false,
            profiles: Vec::new(),
            readings: Vec::new(),
        }
    }
}

impl PanelState {
    /// Finds a profile by its stable key.
    pub fn profile(&self, key: &str) -> Option<&ProfileState> {
        self.profiles.iter().find(|item| item.key == key)
    }
}

/// User-editable values collected on the Connect page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DeviceDraft {
    pub key: String,
    pub name: String,
    pub icon: String,
    pub icon_path: String,
    pub tray_icon: String,
    pub tray_icon_path: String,
    pub enabled: bool,
    pub notify: bool,
    pub show_in_tray: bool,
    pub low_percent: u64,
    pub json: String,
    pub evidence: String,
    pub expected: String,
    pub driver: String,
}

/// Settings that can be changed without opening the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DevicePatch {
    Enabled(bool),
    ShowInTray(bool),
}

/// A local resource opened in the user's default application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenTarget {
    Project,
    Log,
    Release,
}

/// Window intentions. No JSON key names cross this boundary.
#[derive(Debug, Clone)]
pub(crate) enum Command {
    Refresh,
    SetInterval(u64),
    SetLow(u64),
    SetAutostart(bool),
    SetNotify(bool),
    CheckUpdate,
    DownloadUpdate {
        url: String,
        tag: String,
        digest: String,
        size: u64,
    },
    Candidates,
    Scan {
        vid: u16,
        pid: u16,
    },
    Test(DeviceDraft),
    Prompt(DeviceDraft),
    Save(DeviceDraft),
    Patch {
        key: String,
        change: DevicePatch,
    },
    PickIcon,
    Open(OpenTarget),
    Delete(String),
}

/// A discovered HID candidate shown in the wizard.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct CandidateState {
    pub name: String,
    pub vid: u16,
    pub pid: u16,
    pub evidence: String,
    pub auto: bool,
}

/// Typed receipt for a command or completed background job.
#[derive(Debug, Clone, Default)]
pub(crate) struct Receipt {
    pub ok: bool,
    pub message: Option<String>,
    pub error: Option<String>,
    pub text: Option<String>,
    pub line: Option<String>,
    pub path: Option<String>,
    pub state: Option<PanelState>,
    pub job: Option<u64>,
    pub done: bool,
    pub result: Option<Box<Receipt>>,
    pub proved: bool,
    pub saved: bool,
    pub hint: Option<String>,
    pub body: Option<String>,
    pub new: bool,
    pub tag: Option<String>,
    pub asset: Option<String>,
    pub digest: Option<String>,
    pub size: u64,
    pub devices: Vec<CandidateState>,
}

impl Receipt {
    /// Converts the legacy dynamic response at the outermost boundary only.
    pub fn decode(value: serde_json::Value) -> Self {
        fn string(value: &serde_json::Value, key: &str) -> Option<String> {
            value.get(key).and_then(serde_json::Value::as_str).map(str::to_owned)
        }
        fn unsigned(value: &serde_json::Value, key: &str) -> Option<u64> {
            value.get(key).and_then(serde_json::Value::as_u64)
        }
        fn boolean(value: &serde_json::Value, key: &str) -> bool {
            value.get(key).and_then(serde_json::Value::as_bool).unwrap_or(false)
        }
        let state = value.get("state").cloned().and_then(|state| {
            serde_json::from_value::<PanelState>(state)
                .map_err(|error| crate::diag_err!("界面状态格式不匹配：{error}"))
                .ok()
        });
        let devices = value
            .get("devices")
            .cloned()
            .and_then(|devices| {
                serde_json::from_value::<Vec<CandidateState>>(devices)
                    .map_err(|error| crate::diag_err!("候选设备格式不匹配：{error}"))
                    .ok()
            })
            .unwrap_or_default();
        Self {
            ok: boolean(&value, "ok"),
            message: string(&value, "message"),
            error: string(&value, "error"),
            text: string(&value, "text"),
            line: string(&value, "line"),
            path: string(&value, "path"),
            state,
            job: unsigned(&value, "job"),
            done: boolean(&value, "done"),
            result: value
                .get("result")
                .cloned()
                .filter(|item| item.is_object())
                .map(|item| Box::new(Self::decode(item))),
            proved: boolean(&value, "proved"),
            saved: boolean(&value, "saved"),
            hint: string(&value, "hint"),
            body: string(&value, "body"),
            new: boolean(&value, "new"),
            tag: string(&value, "tag"),
            asset: string(&value, "asset"),
            digest: string(&value, "digest"),
            size: unsigned(&value, "size").unwrap_or(0),
            devices,
        }
    }
}
