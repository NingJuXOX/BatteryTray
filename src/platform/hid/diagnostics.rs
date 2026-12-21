//! Native evidence only: descriptor IDs, ancestry and access-mode probes.
use super::*;
use serde::Serialize;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_IDW, CM_Get_Parent, SetupDiOpenDeviceInterfaceW, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::HumanInterfaceDevice::{HidP_GetButtonCaps, HidP_Output, HIDP_BUTTON_CAPS};

pub use crate::diagnostics::ReportIds;

/// All IDs come from the Windows parser; no ID scan or report is sent.
pub fn report_ids(path: &str) -> Result<ReportIds> {
    let handle = open_raw(path, 0, FILE_FLAGS_AND_ATTRIBUTES(0))?;
    let mut preparsed = PHIDP_PREPARSED_DATA(0);
    // SAFETY: writable pointer; allocation is freed below on every successful load.
    let loaded = unsafe { HidD_GetPreparsedData(handle, &mut preparsed) }.as_bool();
    let result = if !loaded {
        Err(hid_error("HidD_GetPreparsedData"))
    } else {
        ids_from_parser(preparsed)
    };
    if loaded {
        // SAFETY: allocated by HidD above and freed exactly once.
        let _freed = unsafe { HidD_FreePreparsedData(preparsed) };
    }
    close_handle(handle);
    result
}

fn ids_from_parser(preparsed: PHIDP_PREPARSED_DATA) -> Result<ReportIds> {
    let mut caps = HIDP_CAPS::default();
    // SAFETY: preparsed is live; caps is writable POD storage.
    if unsafe { HidP_GetCaps(preparsed, &mut caps) } != HIDP_STATUS_SUCCESS {
        return Err(BatteryTrayError::Hid("HidP_GetCaps 无法解析报告元数据".to_owned()));
    }
    let mut ids = ReportIds::default();
    for (kind, values, buttons, target) in [
        (HidP_Input, caps.NumberInputValueCaps, caps.NumberInputButtonCaps, &mut ids.input),
        (HidP_Output, caps.NumberOutputValueCaps, caps.NumberOutputButtonCaps, &mut ids.output),
        (HidP_Feature, caps.NumberFeatureValueCaps, caps.NumberFeatureButtonCaps, &mut ids.feature),
    ] {
        if values > 0 {
            let mut data = vec![HIDP_VALUE_CAPS::default(); usize::from(values)];
            let mut count = values;
            // SAFETY: array holds count entries; preparsed is live for this call.
            if unsafe { HidP_GetValueCaps(kind, data.as_mut_ptr(), &mut count, preparsed) } != HIDP_STATUS_SUCCESS {
                return Err(BatteryTrayError::Hid("HidP_GetValueCaps 失败；报告 ID 列表不完整".to_owned()));
            }
            target.extend(data.iter().take(usize::from(count)).map(|item| item.ReportID));
        }
        if buttons > 0 {
            let mut data = vec![HIDP_BUTTON_CAPS::default(); usize::from(buttons)];
            let mut count = buttons;
            // SAFETY: same live parser and correctly sized writable array.
            if unsafe { HidP_GetButtonCaps(kind, data.as_mut_ptr(), &mut count, preparsed) } != HIDP_STATUS_SUCCESS {
                return Err(BatteryTrayError::Hid("HidP_GetButtonCaps 失败；报告 ID 列表不完整".to_owned()));
            }
            target.extend(data.iter().take(usize::from(count)).map(|item| item.ReportID));
        }
        target.sort_unstable();
        target.dedup();
    }
    Ok(ids)
}

#[derive(Debug, Clone, Serialize)]
pub struct TransportEvidence {
    pub transport: String,
    /// Opaque hash of a USB physical-parent identity, never its serial/path.
    pub device_id: Option<String>,
    pub ancestry_kinds: Vec<String>,
}

/// Walk devnodes instead of inferring USB/Bluetooth from a product name.
pub fn transport_evidence(path: &str) -> Result<TransportEvidence> {
    // SAFETY: HidD_GetHidGuid returns a value and owns no resources.
    let guid = unsafe { HidD_GetHidGuid() };
    // SAFETY: GUID is live; no enumerator or parent window is supplied.
    let info =
        DeviceInfoSet(unsafe { SetupDiGetClassDevsW(Some(&guid), PCWSTR::null(), None, DIGCF_DEVICEINTERFACE | DIGCF_PRESENT) }?);
    let path = wide(path);
    let mut interface = SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
    // SAFETY: all pointer arguments are live writable structures of cbSize.
    unsafe { SetupDiOpenDeviceInterfaceW(info.0, PCWSTR(path.as_ptr()), 0, Some(&mut interface)) }?;
    let mut required = 0;
    // SAFETY: documented sizing call; only required is written.
    let _sizing = unsafe { SetupDiGetDeviceInterfaceDetailW(info.0, &interface, None, 0, Some(&mut required), None) };
    if !(8..=65536).contains(&required) {
        return Err(BatteryTrayError::Hid("接口详情长度无效".to_owned()));
    }
    let mut storage = vec![0_u8; required as usize];
    let detail = storage.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
    // SAFETY: storage has required bytes; SDK requires this fixed cbSize prefix.
    unsafe {
        (*detail).cbSize = if size_of::<usize>() == 8 { 8 } else { 6 };
    }
    let mut node = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
    // SAFETY: correctly sized detail buffer and initialized output devnode.
    unsafe { SetupDiGetDeviceInterfaceDetailW(info.0, &interface, Some(detail), required, None, Some(&mut node)) }?;
    let mut current = node.DevInst;
    let mut kinds = Vec::new();
    let mut usb_parent = None;
    for _ in 0..16 {
        let mut buffer = [0_u16; 1024];
        // SAFETY: current is a SetupAPI devnode; buffer is bounded writable UTF-16.
        if unsafe { CM_Get_Device_IDW(current, &mut buffer, 0) }.0 != 0 {
            break;
        }
        let end = buffer.iter().position(|value| *value == 0).unwrap_or(buffer.len());
        let id = String::from_utf16_lossy(&buffer[..end]).to_uppercase();
        kinds.push(id.split('\\').next().unwrap_or("UNKNOWN").to_owned());
        if id.starts_with("BTH") || id.starts_with("BLUETOOTH") {
            return Ok(TransportEvidence { transport: "bluetooth".to_owned(), device_id: None, ancestry_kinds: kinds });
        }
        if id.starts_with("USB\\VID_") && !id.split('\\').nth(1).unwrap_or("").contains("&MI_") {
            usb_parent = Some(id);
            break;
        }
        let mut parent = 0;
        // SAFETY: parent receives the immediate parent of a valid devnode.
        if unsafe { CM_Get_Parent(&mut parent, current, 0) }.0 != 0 {
            break;
        }
        current = parent;
    }
    use sha2::{Digest, Sha256};
    let device_id = usb_parent.map(|id| {
        Sha256::digest(id.as_bytes())[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    });
    Ok(TransportEvidence {
        transport: if device_id.is_some() { "usb" } else { "unknown" }.to_owned(),
        device_id,
        ancestry_kinds: kinds,
    })
}

/// Probe the exact access flags independently; successful handles close before
/// the next mode. No query is sent and no process ownership is inferred.
pub fn access_probe(path: &str) -> serde_json::Value {
    let mut outcomes = Vec::new();
    for (mode, access) in [
        ("metadata", 0),
        ("input_read", GENERIC_READ.0),
        ("feature_output_rw", GENERIC_READ.0 | GENERIC_WRITE.0),
    ] {
        let result = open_raw(path, access, FILE_FLAG_OVERLAPPED);
        match result {
            Ok(handle) => { close_handle(handle); outcomes.push(serde_json::json!({"mode":mode,"ok":true,"win32_code":0})); }
            Err(error) => outcomes.push(serde_json::json!({"mode":mode,"ok":false,"win32_code":error.win32_code(),"error":error.to_string(),"classification":crate::diagnostics::classify_code(error.win32_code())})),
        }
    }
    outcomes.into()
}

/// USB parents are enumerated even when a gamepad/audio device exposes no HID
/// collection. This is metadata evidence, never an XInput-to-HID guess.
pub fn usb_inventory() -> Result<Vec<serde_json::Value>> {
    use sha2::{Digest, Sha256};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiEnumDeviceInfo, SetupDiGetDeviceRegistryPropertyW, DIGCF_ALLCLASSES, SETUP_DI_REGISTRY_PROPERTY, SPDRP_CLASS,
        SPDRP_DEVICEDESC, SPDRP_SERVICE,
    };
    let enumerator = wide("USB");
    // SAFETY: all present device classes in the USB enumerator; no device I/O.
    let info = DeviceInfoSet(unsafe {
        SetupDiGetClassDevsW(None, PCWSTR(enumerator.as_ptr()), None, DIGCF_PRESENT | DIGCF_ALLCLASSES)
    }?);
    let property = |node: &SP_DEVINFO_DATA, kind: SETUP_DI_REGISTRY_PROPERTY| {
        let mut buffer = [0_u8; 2048];
        let mut reg_type = 0;
        // SAFETY: initialized devnode and bounded writable registry-property buffer.
        if unsafe { SetupDiGetDeviceRegistryPropertyW(info.0, node, kind, Some(&mut reg_type), Some(&mut buffer), None) }.is_err()
            || ![1, 2].contains(&reg_type)
        {
            return String::new();
        }
        let utf16 = buffer
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .take_while(|value| *value != 0)
            .collect::<Vec<_>>();
        String::from_utf16_lossy(&utf16)
    };
    let mut devices = Vec::new();
    for index in 0..4096 {
        let mut node = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        // SAFETY: initialized writable devnode and live SetupAPI set.
        match unsafe { SetupDiEnumDeviceInfo(info.0, index, &mut node) } {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NO_MORE_ITEMS.0) => break,
            Err(error) => return Err(error.into()),
        }
        let mut buffer = [0_u16; 1024];
        // SAFETY: read a valid devnode ID into a bounded writable array.
        if unsafe { CM_Get_Device_IDW(node.DevInst, &mut buffer, 0) }.0 != 0 {
            continue;
        }
        let end = buffer.iter().position(|value| *value == 0).unwrap_or(buffer.len());
        let id = String::from_utf16_lossy(&buffer[..end]).to_uppercase();
        let Some((vid, pid)) = usb_parent_ids(&id) else { continue };
        let device_id = Sha256::digest(id.as_bytes())[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        devices.push(serde_json::json!({"vid":vid,"pid":pid,"brand":crate::diagnostics::brand_name(vid),"device_id":device_id,
            "transport":"usb","product":property(&node,SPDRP_DEVICEDESC),"driver_service":property(&node,SPDRP_SERVICE),
            "device_class":property(&node,SPDRP_CLASS),"interface_ids":[],"evidence":"present physical USB devnode; no battery query sent"}));
        if devices.len() >= 512 {
            break;
        }
    }
    Ok(devices)
}

fn usb_parent_ids(id: &str) -> Option<(u16, u16)> {
    if !id.starts_with("USB\\VID_") || id.split('\\').nth(1)?.contains("&MI_") {
        return None;
    }
    let part = |prefix: &str| {
        id.split(prefix)
            .nth(1)?
            .get(..4)
            .and_then(|text| u16::from_str_radix(text, 16).ok())
    };
    Some((part("VID_")?, part("PID_")?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn usb_parent_parse_does_not_treat_functions_or_bluetooth_as_units() {
        assert_eq!(usb_parent_ids("USB\\VID_1532&PID_00BE\\PRIVATE-ID"), Some((0x1532, 190)));
        assert_eq!(usb_parent_ids("USB\\VID_1532&PID_00BE&MI_01\\PRIVATE-ID"), None);
        assert_eq!(usb_parent_ids("BTHENUM\\VID_1532&PID_00BE\\PRIVATE-ID"), None);
        assert_eq!(usb_parent_ids("USB\\ROOT_HUB30\\PRIVATE-ID"), None);
    }
}
