//! Device draft construction, protocol merging, and validation helpers for the
//! studio panel.

use super::CandidateState;
use super::{save_error, DeviceDraft};
use crate::profiles::{
    custom_profile, next_uid, protocol_document, slug, unique_key, validate_profile, DeviceProfile, ICON_KINDS, MAX_PROFILES,
};
use serde_json::Value;
use std::path::Path;

pub(super) fn unchanged_protocol(profiles: &[DeviceProfile], p: &DeviceProfile) -> bool {
    profiles.iter().any(|old| {
        old.key == p.key
            && (!p.enabled || old.enabled)
            && old.protocol == p.protocol
            && old.match_ == p.match_
            && old.request == p.request
            && old.response == p.response
    })
}

impl DeviceDraft {
    pub(super) fn reference_percent(&self) -> std::result::Result<Option<u8>, String> {
        let text = self.reference.trim();
        if text.is_empty() {
            return Ok(None);
        }
        text.parse::<u8>()
            .ok()
            .filter(|n| *n <= 100)
            .map(Some)
            .ok_or_else(|| "参考电量请输入 0 到 100 的整数，或留空".into())
    }

    pub(crate) fn warnings(&self) -> Vec<&'static str> {
        let Ok(value) = serde_json::from_str::<Value>(&self.json) else {
            return Vec::new();
        };
        crate::profiles::import_protocol(&custom_profile("preview", "preview", 1), &value)
            .map(|p| crate::profiles::protocol_warnings(&p))
            .unwrap_or_default()
    }

    pub(crate) fn begin_alternate(&mut self, target: Option<&CandidateState>) -> std::result::Result<(), String> {
        if self.key.is_empty() || self.editing_alternate {
            return Err("请先选择已保存的设备".into());
        }
        let next = if let Some(item) = target {
            let mut doc: Value = serde_json::from_str(&self.json).map_err(|e| e.to_string())?;
            let seed: Value = serde_json::from_str(&item.seed_json).map_err(|e| e.to_string())?;
            if doc["match"]["vid"] != seed["match"]["vid"] || doc["match"]["pid"] == seed["match"]["pid"] {
                return Err("请选择同一设备另一连接模式的 PID".into());
            }
            doc["match"] = seed["match"].clone();
            serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?
        } else if !self.alternate_json.is_empty() {
            self.alternate_json.clone()
        } else {
            return Err("未绑定备用连接".into());
        };
        self.seed_json = std::mem::replace(&mut self.json, next);
        self.reference.clear();
        self.editing_alternate = true;
        self.remove_alternate = false;
        Ok(())
    }

    pub(crate) fn blank(low_percent: u8) -> Self {
        Self {
            icon: "mouse".into(),
            tray_icon: "mouse".into(),
            enabled: true,
            show_in_tray: true,
            notify: true,
            low_percent,
            ..Self::default()
        }
    }

    pub(super) fn from_profile(profile: &DeviceProfile, notify: bool, editing: bool) -> Self {
        let json = if editing {
            protocol_document(profile)
                .ok()
                .and_then(|v| serde_json::to_string_pretty(&v).ok())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let icon = if profile.icon.is_empty() {
            "mouse".into()
        } else {
            profile.icon.clone()
        };
        let icon_path = if icon == "custom" {
            profile.icon_path.clone()
        } else {
            String::new()
        };
        let tray_icon = if profile.tray_icon.is_empty() {
            icon.clone()
        } else {
            profile.tray_icon.clone()
        };
        let tray_icon_path = if tray_icon == "custom" {
            profile.tray_icon_path.clone()
        } else {
            String::new()
        };
        Self {
            key: profile.key.clone(),
            name: profile.name.clone(),
            icon,
            icon_path,
            tray_icon,
            tray_icon_path,
            enabled: profile.enabled,
            notify,
            show_in_tray: profile.show_in_tray,
            low_percent: profile.low_percent,
            json,
            alternate_json: profile
                .alternate_protocol
                .as_ref()
                .filter(|_| editing)
                .and_then(|doc| serde_json::to_string_pretty(doc).ok())
                .unwrap_or_default(),
            editing_alternate: false,
            prefer_alternate: false,
            remove_alternate: false,
            reference: String::new(),
            evidence: String::new(),
            seed_json: String::new(),
        }
    }
}

pub(super) fn validated_profile(profiles: &[DeviceProfile], draft: &DeviceDraft) -> std::result::Result<DeviceProfile, String> {
    let profile = compose(profiles, draft)?;
    let errors = validate_profile(&profile);
    if errors.is_empty() {
        Ok(profile)
    } else {
        Err(errors.join("\n"))
    }
}

pub(super) fn compose(profiles: &[DeviceProfile], draft: &DeviceDraft) -> std::result::Result<DeviceProfile, String> {
    let key = draft.key.trim();
    let json_text = draft.json.trim();
    let mut name = draft.name.trim().to_owned();
    if name.is_empty() {
        name = serde_json::from_str::<Value>(json_text)
            .ok()
            .and_then(|value| value.get("name").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
    }
    if name.is_empty() {
        return Err("请先填写设备名。".to_owned());
    }
    let existing = profiles.iter().find(|item| item.key == key && !key.is_empty());
    let mut profile = if json_text.is_empty() {
        match existing {
            Some(seed) => seed.clone(),
            None => return Err("新设备需要一份协议 JSON，里面要有 VID、PID 和请求字节。".to_owned()),
        }
    } else {
        let seed = if let Some(seed) = existing {
            seed.clone()
        } else {
            if profiles.len() >= MAX_PROFILES {
                return Err(format!("最多支持 {MAX_PROFILES} 台设备。"));
            }
            let (new_key, uid) = allocate_identity(profiles, &name);
            custom_profile(&new_key, &name, uid)
        };
        merge_protocol(&seed, json_text)?
    };
    if draft.editing_alternate {
        let base = existing.ok_or("主设备已变化，请重新选择")?;
        if json_text.is_empty() || profile.match_.vid != base.match_.vid || profile.match_.pid == base.match_.pid {
            return Err("备用连接需填写同一 VID、不同 PID 的协议".into());
        }
        if profiles.iter().any(|item| {
            item.key != base.key
                && item.match_.vid == profile.match_.vid
                && (item.match_.pid == profile.match_.pid
                    || item
                        .alternate()
                        .ok()
                        .flatten()
                        .is_some_and(|alt| alt.match_.pid == profile.match_.pid))
        }) {
            return Err("此连接的 PID 已属于其他设备，请先核对设备列表。".into());
        }
        if !base.enabled || !draft.enabled {
            return Err("请先启用主设备，再单独验证备用连接".into());
        }
        if protocol_document(base).map_err(save_error)?
            != serde_json::from_str::<Value>(&draft.seed_json).map_err(|e| e.to_string())?
        {
            return Err("主协议已变化，请重新选择设备".into());
        }
        profile.alternate_protocol = None;
    } else if draft.remove_alternate {
        profile.alternate_protocol = None;
    }
    profile.name = name;
    profile.icon = accept_icon(draft.icon.trim(), &profile)?;
    if !draft.tray_icon.trim().is_empty() {
        profile.tray_icon = accept_icon(draft.tray_icon.trim(), &profile)?;
    }
    for (icon, path, picked) in [
        (&profile.icon, &mut profile.icon_path, draft.icon_path.trim()),
        (&profile.tray_icon, &mut profile.tray_icon_path, draft.tray_icon_path.trim()),
    ] {
        if icon == "custom" {
            if !picked.is_empty() {
                crate::icon::validate_image_file(Path::new(picked)).map_err(|error| error.to_string())?;
                picked.clone_into(path);
            }
        } else if !icon.is_empty() {
            path.clear();
        }
    }
    profile.enabled = draft.enabled;
    profile.show_in_tray = draft.show_in_tray;
    profile.low_percent = draft.low_percent.min(100);
    Ok(profile)
}

fn accept_icon(requested: &str, seed: &DeviceProfile) -> std::result::Result<String, String> {
    let icon = if requested.is_empty() { seed.icon.as_str() } else { requested };
    if ICON_KINDS.contains(&icon) {
        Ok(icon.to_owned())
    } else {
        Err(format!("不支持的图标：{icon}"))
    }
}

fn allocate_identity(profiles: &[DeviceProfile], name: &str) -> (String, u32) {
    let key = unique_key(slug(name), |key| profiles.iter().any(|item| item.key == key));
    (key, next_uid(profiles))
}

pub(super) fn merge_protocol(seed: &DeviceProfile, text: &str) -> std::result::Result<DeviceProfile, String> {
    let incoming: Value =
        serde_json::from_str(text).map_err(|error| format!("JSON 格式错误：第 {} 行第 {} 列", error.line(), error.column()))?;
    crate::profiles::import_protocol(seed, &incoming)
}
