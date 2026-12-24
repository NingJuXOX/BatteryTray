//! Candidate discovery, single-attempt protocol trials, and AI correction
//! prompt generation for the studio panel.

use super::{CandidateState, Effect, Outcome};
use crate::platform::hid::WindowsHidBackend;
use crate::profiles::{protocol_document, DeviceProfile};
use crate::protocol::ReadingStatus;
use serde_json::{json, Value};

pub(super) fn list_candidates() -> Outcome {
    let items = crate::candidates::candidates().map_err(|error| format!("枚举 HID 设备失败：{error}"))?;
    let devices = items
        .into_iter()
        .map(|item| {
            let detected = item.standard_battery("new_device", 1);
            let evidence = match &detected {
                Some(found) => format!("{}\n{}", item.evidence(), found.evidence),
                None => item.evidence(),
            };
            let seed = detected
                .as_ref()
                .map(|found| found.profile.clone())
                .unwrap_or_else(|| item.seed_profile("new_device", 1));
            let seed_json = protocol_document(&seed)
                .and_then(|value| serde_json::to_string(&value).map_err(Into::into))
                .unwrap_or_default();
            CandidateState { name: item.name, vid: item.vid, pid: item.pid, evidence, auto: detected.is_some(), seed_json }
        })
        .collect();
    Ok(Effect::Candidates(devices))
}

pub(super) fn run_test(mut profile: DeviceProfile, reference: Option<u8>) -> Outcome {
    // A trial must only validate the exact protocol shown in the editor.
    profile.alternate_protocol = None;
    let (reading, evidence) = crate::analysis::wizard_read(WindowsHidBackend::new(), &profile);
    let mut result = test_result(&reading, reference);
    if let Effect::Tested { eligible: false, correction, .. } = &mut result {
        *correction = Some(correction_prompt(&profile, &reading, reference, &evidence)?);
    }
    Ok(result)
}

pub(super) fn correction_prompt(
    profile: &DeviceProfile,
    reading: &crate::protocol::Reading,
    reference: Option<u8>,
    evidence: &Value,
) -> std::result::Result<String, String> {
    let mut document = protocol_document(profile).map_err(|e| e.to_string())?;
    if let Some(fields) = document["match"].as_object_mut() {
        fields.remove("product_contains");
    }
    let report = crate::device_api::protocol_probe_result(profile, reading, reference);
    let mut fields = json!({"protocol_json":document,"trial":evidence});
    for key in [
        "status",
        "expect",
        "percent",
        "reference_matches",
        "failure_reason",
        "attempts_used",
        "read_report_id",
        "read_report_id_source",
        "feature_len",
        "warnings",
    ] {
        fields[key] = report[key].clone();
    }
    for key in ["win32_code", "ignored_reports", "matched", "valid", "battery_raw"] {
        if let Some(value) = reading.detail.get(key) {
            fields[key] = value.clone();
        }
    }
    // Avoid free-form OS errors, paths and protocol fields not intended for sharing.
    let hint = match report["failure_reason"].as_str() {
        Some("invalid_status") => "请核对成功码和忙、离线规则，不把通用失败一律判为休眠。",
        Some("invalid_raw") => "原值命中排除列表，请核实设备在线和该型号的哨兵值定义。",
        Some("short_response") => "响应长度不足，核对 Report ID、读长度与完整报告偏移。",
        Some("transport_error") => "先排查系统错误码、接口和报文长度，勿放宽响应校验。",
        _ if report["reference_matches"] == false && report["decoded_read"] == true => {
            "读数偏离参考电量，请核对响应来源、偏移、倍率和取整。"
        }
        _ if report["failure_reason"].is_null() => "请核对接口选择、连接状态、访问权限和报告身份。",
        _ => report["revise"].as_str().unwrap_or_default(),
    };
    let output = if crate::profiles::transfer_modes(profile).0 == "output" && profile.protocol != "logitech_hidpp" {
        format!("\ntrial.wire 中 arm_input 表示预监听，output_interrupt 表示 WriteFile，output 表示默认发送路径。按 ok 和 win32_code 定位失败阶段。预监听失败时未发送，已用 interrupt 时勿重复盲试。\n{}", crate::profiles::OUTPUT_GUIDANCE)
    } else {
        String::new()
    };
    Ok(format!("请根据本次 BatteryTray 试读纠正协议。{hint}{output}\n仅用 BatteryTray 实机诊断，仅按目标型号官方只读查询证据修订，保留身份校验。不得遍历命令、自动唤醒或写配置。证据不足时说明还需什么。证据充分时只返回 protocol、match、request、response 组成的单个 JSON。产品字符串条件已省略，请提醒用户保留本地限定。未记录的输入不可猜测。\n{fields}"))
}

pub(super) fn test_result(reading: &crate::protocol::Reading, reference: Option<u8>) -> Effect {
    let decoded = crate::analysis::decoded_reading(reading);
    let close = reading.percent.zip(reference).is_none_or(|(a, b)| a.abs_diff(b) <= 10);
    let line = match (decoded, reading.percent, reference) {
        (true, Some(n), Some(r)) if !close => format!("试读 {n}%，参考 {r}%，相差超过 10 个百分点。"),
        (true, Some(n), _) => format!(
            "试读 {n}%{}。请核对设备当前电量及在线状态。",
            if reading.status == ReadingStatus::Charging {
                "（充电中）"
            } else {
                ""
            }
        ),
        _ if !reading.message.is_empty() => reading.message.clone(),
        _ => reading.line(),
    };
    Effect::Tested { line, eligible: decoded && close, correction: None }
}
