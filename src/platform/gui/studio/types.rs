//! Typed data shared by the studio session and the window.
use super::release::ReleaseAsset;
use crate::platform::system::AutostartState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PanelState {
    pub page: String,
    pub focus: Option<String>,
    pub interval: u32,
    pub low: u8,
    pub autostart: AutostartState,
    pub notify: bool,
    pub sequence: u64,
    pub published_ms: i64,
    pub stale: bool,
    pub cards: Vec<Card>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Card {
    pub device: DeviceDraft,
    pub percent: Option<u8>,
    pub status: crate::protocol::ReadingStatus,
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
    pub low_percent: u8,
    pub json: String,
    pub evidence: String,
    pub seed_json: String,
    pub reference: String,
    pub alternate_json: String,
    pub editing_alternate: bool,
    pub prefer_alternate: bool,
    pub remove_alternate: bool,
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
    DownloadUpdate { tag: String, asset: ReleaseAsset },
    Candidates,
    Scan { vid: u16, pid: u16, request_id: u64 },
    Test { draft: DeviceDraft, confirmed: bool },
    Prompt(DeviceDraft),
    Save(DeviceDraft),
    MoveDevice { key: String, target: String },
    PickIcon { tray: bool },
    Open(OpenTarget),
    Delete(String),
}

/// A discovered HID candidate shown in the wizard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CandidateState {
    pub name: String,
    pub vid: u16,
    pub pid: u16,
    pub evidence: String,
    pub auto: bool,
    pub seed_json: String,
}

#[derive(Debug, Default)]
pub(crate) struct UpdateInfo {
    pub hint: String,
    pub tag: String,
    pub body: String,
    pub asset: Option<ReleaseAsset>,
}

/// Each command and worker completion produces one specific outcome.
pub(crate) type Outcome = Result<Effect, String>;

#[derive(Debug)]
pub(crate) enum Effect {
    None,
    Started,
    Notice(String),
    Changed(String),
    Reordered,
    Saved,
    Prompt(String),
    Icon {
        tray: bool,
        path: String,
    },
    Candidates(Vec<CandidateState>),
    Scanned {
        request_id: u64,
        evidence: String,
    },
    Tested {
        line: String,
        eligible: bool,
        correction: Option<String>,
    },
    Update(UpdateInfo),
    Downloaded {
        path: String,
        digest: [u8; 32],
        size: u64,
    },
}
