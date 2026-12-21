//! Portable diagnostic policy and evidence-bound automatic query recipes.
use crate::battery::HidInterface;
use crate::profiles::{custom_profile, DeviceProfile, MatchConfig, ResponseByteMatch};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReportIds {
    pub input: Vec<u8>,
    pub output: Vec<u8>,
    pub feature: Vec<u8>,
}

/// Access denied, silence and our own mutex are not proof of a vendor owner.
pub fn classify_code(code: Option<u32>) -> &'static str {
    match code {
        Some(0) => "none",
        Some(32 | 33) => "sharing_conflict_owner_unknown",
        Some(5) => "access_denied_owner_unknown",
        Some(1 | 50) => "operation_not_supported",
        Some(87 | 1784) => "invalid_parameter_or_report",
        Some(2 | 6 | 1167) => "device_or_handle_unavailable",
        Some(121 | 258 | 1460) => "timeout_not_proof_of_exclusive_access",
        Some(_) => "native_error",
        None => "no_native_error_evidence",
    }
}

pub fn brand_name(vid: u16) -> &'static str {
    match vid {
        0x046D => "Logitech",
        0x0B05 => "ASUS",
        0x1532 => "Razer",
        0x1038 => "SteelSeries",
        0x1b1c => "Corsair",
        _ => "Other",
    }
}

/// Community implementations are cross-checks, never authorization to query.
pub fn community_reference(vid: u16) -> &'static str {
    match vid {
        0x046d => "Solaar https://github.com/pwr-Solaar/Solaar （0x1001 电压不可直接当百分比）",
        0x1532 => "OpenRazer https://github.com/openrazer/openrazer",
        0x1038 => "HeadsetControl https://github.com/Sapd/HeadsetControl",
        0x1b1c => {
            "ckb-next https://github.com/ckb-next/ckb-next ，耳机另查 HeadsetControl https://github.com/Sapd/HeadsetControl"
        }
        _ => "",
    }
}

pub fn brand_guide(vid: u16, pid: u16) -> Value {
    let (sources, method, limitation) = match vid {
        0x046D => (vec!["https://logiwebconnect.com/main.js".to_owned()],
            "HID++ 2.x: 版本确认 → ROOT 动态索引 → 0x1004 百分比能力/状态，回退 0x1000；核对接收器槽位、功能号和软件事务号。双集合须核对 Output 0x10（7B）与 Input 0x10（7B）或 0x11（20B）。",
            "Web Connect 不是 G HUB；0x1004 的 battery_level 是等级，百分比为 state_of_charge。其他电池功能如电压/等级不能直接当百分比；不要复制另一型号索引。"),
        0x0B05 => (vec![format!("https://gearlink.asus.com/view/{pid}/manifest.json")],
            "manifest 的 version/bundleId → main/preload → shared chunk → 目标型号实例的 getPowerInfo/fetchPowerInfo → makeCommand/sendReport。核实控制/事件接口、Report ID、USB/RF 长度及回包前缀，区分充电与休眠字段。",
            "已绑定的 ASUS PID 才自动发送查询。其他型号只采集声明报告/标准字段并给出此路线；共享 chunk 内同名鼠标/键盘函数不能混用，WebSocket class_id 不是 HID 字节。"),
        0x1532 => (vec!["https://synapse.razer.com/dashboard/AvailableDevices.json".to_owned(), format!("https://synapse.razer.com/products/{pid}/")],
            "设备清单区分本体/接收器 PID → products/PID 实际 JS → 目标协议类 → getBatteryLevel/getBatteryStatus → 构帧/校验/事务号 → sendFeatureReport/receiveFeatureReport。按实际声明 ID 和长度验证。核对忙/离线状态码、成功码和允许重发的间隔。",
            "不同 Razer 协议类并不共用一份固定报文；未完成型号调用链绑定时不自动发私有查询。电量与充电可能是两条命令，raw/255 的 floor 换算和 90/91 等长度口径须核实，不能只搜电池图标。"),
        0x1038 => (Vec::new(), "按目标耳机和接收器的官方读取路径核对声明的 Feature ID。非零 ID 显式填 request.read_report_id。",
            "请求 ID 与 response.report_id 可以不同，不遍历 ID 或套用其他型号命令。"),
        0x1b1c => (Vec::new(),"先确认接收器 PID、型号及官方驱动的电量查询，再对照 ckb-next 或 HeadsetControl 的对应型号。","不同连接模式的报文与状态码可能不同，不按品牌套用命令。"),
        _ => (Vec::new(), "先试标准 HID Battery Strength；再依据该型号官方驱动确认传输和解码。", "没有标准字段不代表不支持电量；没有证据时不生成查询字节。"),
    };
    json!({"brand":brand_name(vid),"sources":sources,"community_reference":community_reference(vid),"method":method,"limitations":limitation,
        "device_types":["mouse","keyboard","headset","gamepad"],
        "gamepad_note":"USB 手柄可能仅暴露 XInput/私有驱动而无可读 HID 电量；此工具不会把其他控制器电量猜配给目标 VID/PID。报告此能力缺口，后续按型号评估系统电池 API。",
        "connection_note":"范围仅 USB 有线与 USB 2.4G 接收器。USB 总线证据不能证明无线终端已连接；Bluetooth 不在自动试读范围。",
        "agent_steps":["先阅读每阶段原始错误码，不能凭无响应声称独占。", "有共享冲突时保留报告并停在诊断阶段，不退出进程、重启服务或提权。", "从官方来源取得具体型号证据后，以本 EXE --analyze --protocol 候选.json 再试并附完整报告。", "最终协议仍须用户核对真实电量；失败时提交报告给维护者，不编造成功。"]})
}

pub fn seed(interface: &HidInterface) -> DeviceProfile {
    let mut profile = custom_profile("analysis_probe", &interface.product, 1);
    if profile.name.trim().is_empty() {
        profile.name = "HID analysis".to_owned();
    }
    profile.match_ = MatchConfig {
        vid: interface.vendor_id,
        pid: interface.product_id,
        usage_page: Some(interface.usage_page),
        usage: Some(interface.usage),
        interface_number: interface.interface_number,
        input_len: interface.input_len,
        output_len: interface.output_len,
        feature_len: interface.feature_len,
        ..MatchConfig::default()
    };
    profile.request.timeout_ms = 600;
    profile.request.settle_ms = 30;
    profile
}

/// No search over private commands. These fixed queries are source-bound and
/// gated by VID, PID, collection and declared report IDs/lengths.
pub fn automatic_profiles(interface: &HidInterface, ids: &ReportIds) -> Vec<(DeviceProfile, Value)> {
    let mut profile = seed(interface);
    if interface.usage_page < 0xFF00 {
        return Vec::new();
    }
    if interface.vendor_id == 0x046D
        && ids.output.contains(&0x10)
        && ids.input.iter().any(|id| [0x10, 0x11].contains(id))
        && interface.output_len >= 7
    {
        profile.protocol = "logitech_hidpp".to_owned();
        return vec![(
            profile,
            json!({"recipe":"logitech_hidpp_root","source":"https://logiwebconnect.com/main.js", "functions":["GetProtocolVersionRequest","Feature0000","Feature1004","Feature1000"]}),
        )];
    }
    if interface.vendor_id != 0x0B05
        || ![6934, 6787].contains(&interface.product_id)
        || ids.output.len() != 1
        || !ids.input.contains(&ids.output[0])
        || ![21, 65].contains(&interface.output_len)
    {
        return Vec::new();
    }
    let keyboard = interface.product_id == 6787;
    let report_id = ids.output[0];
    let subcommand = if keyboard { 1 } else { 7 };
    let mut bytes = vec![0_u8; usize::from(interface.output_len)];
    bytes[0] = report_id;
    bytes[1] = 18;
    bytes[2] = subcommand;
    profile.protocol = "hid_exchange".to_owned();
    profile.request.write = "output".to_owned();
    profile.request.read = "input".to_owned();
    profile.request.bytes_hex = crate::protocol::hex_dump(&bytes);
    profile.response.report_id = i32::from(report_id);
    profile.response.battery_offset = if keyboard { 6 } else { 5 };
    // Charging is left disabled until plug/unplug comparison, matching the wizard contract.
    profile.response.match_bytes = [18, subcommand, 0, 0]
        .iter()
        .enumerate()
        .map(|(index, value)| ResponseByteMatch { offset: index as i32 + 1, mask: 255, value: i32::from(*value) })
        .collect();
    let (source, hash) = if keyboard {
        (
            "https://gearlink.asus.com/view/6787/chunk-1.00.22-6787-1784711756-8d8a9d-Cuj2MYi1.js",
            "4d3a7de589948159b3458ab5eaf991bbca6e897d59eb638ca6d281d84b764c7c",
        )
    } else {
        (
            "https://gearlink.asus.com/view/6934/chunk-1.00.04-6934-1781677222-8ec2ef-CEOYheup.js",
            "73b16e87d2faa0b8321b7d27f59bcb85b2b3ca94e9fb6dab47d33071a5a7d5c2",
        )
    };
    vec![(
        profile,
        json!({"recipe":if keyboard {"asus_azoth_power"} else {"asus_keris_ii_ace_power"},"source":source,"sha256":hash,"function":"fetchPowerInfo/getPowerInfo → sendCommandWithResponse → makeCommand/sendReport","hardware_verified":false}),
    )]
}

/// The Markdown is deliberately short; all raw evidence stays in its JSON pair.
pub fn markdown(report: &Value) -> String {
    let mut text = format!(
        "# BatteryTray 设备分析报告\n\n版本：{}\n\n状态：{}\n\n{}\n\n",
        report["tool_version"],
        report["analysis_status"],
        report["summary"].as_str().unwrap_or("")
    );
    text.push_str("## 证据与结论\n\n");
    if let Some(items) = report["findings"].as_array() {
        for finding in items {
            text.push_str(&format!("- {}\n", finding.as_str().unwrap_or("")));
        }
    }
    text.push_str("\n## 品牌分析路线\n\n");
    if let Some(guide) = report.get("brand_guide") {
        for key in ["method", "limitations", "gamepad_note"] {
            if let Some(value) = guide[key].as_str() {
                text.push_str(value);
                text.push_str("\n\n");
            }
        }
        if let Some(reference) = guide["community_reference"].as_str().filter(|text| !text.is_empty()) {
            text.push_str(&format!("社区交叉核对（以目标型号官方证据为准）　{reference}\n\n"));
        }
        if let Some(sources) = guide["sources"].as_array() {
            for source in sources {
                text.push_str(&format!("- {}\n", source.as_str().unwrap_or("")));
            }
        }
    }
    if let Some(interfaces) = report["interfaces"].as_array() {
        text.push_str("\n## 接口访问证据\n\n| 接口 | MI / Usage | 操作 | 结果 / 原始 Win32 码 |\n| --- | --- | --- | --- |\n");
        for interface in interfaces {
            if let Some(probes) = interface["access_probes"].as_array() {
                for probe in probes {
                    text.push_str(&format!(
                        "| {} | {} / {}:{} | {} | {} / {} |\n",
                        interface["interface_id"].as_str().unwrap_or(""),
                        interface["mi"],
                        interface["usage_page"],
                        interface["usage"],
                        probe["mode"].as_str().unwrap_or(""),
                        probe["ok"],
                        probe["win32_code"]
                    ));
                }
            }
            for field in ["contention", "lock_error", "descriptor_error", "skipped", "transport_error"] {
                if let Some(value) = interface.get(field) {
                    text.push_str(&format!("\n接口 {} 的 {field}：{value}\n", interface["interface_id"]));
                }
            }
        }
    }
    if let Some(attempts) = report["attempts"].as_array() {
        text.push_str("\n## 查询尝试\n\n");
        for attempt in attempts {
            text.push_str(&format!(
                "- {}：candidate_read={}\n",
                attempt["source"]["recipe"].as_str().unwrap_or("unknown"),
                attempt["candidate_read"]
            ));
            if let Some(notes) = attempt["warnings"].as_array() {
                for note in notes.iter().filter_map(Value::as_str) {
                    text.push_str(&format!("  - 提醒　{note}\n"));
                }
            }
            if let Some(check) = attempt.get("freshness_check") {
                text.push_str(&format!(
                    "  - 新鲜度：{}；解码={}；重复解码={}；查询发送数={}；对照相同={}；查询依赖现象={}\n  - {}\n  - 后续：{}\n",
                    check["state"].as_str().unwrap_or("unknown"),
                    check["decoded_read"],
                    check["repeatable_decode"],
                    check["successful_query_writes"],
                    check["baseline_equals_response"],
                    check["query_dependency_observed"],
                    check["reason"].as_str().unwrap_or(""),
                    check["next_step"].as_str().unwrap_or("")
                ));
            }
            if let Some(baseline) = attempt.get("baseline").filter(|value| !value.is_null()) {
                text.push_str(&format!(
                    "  - 查询前无发送对照：状态={}，电量={}，原始包={}\n",
                    baseline["status"], baseline["percent"], baseline["detail"]["raw"]
                ));
            }
            if let Some(readings) = attempt["readings"].as_array() {
                for reading in readings {
                    let detail = &reading["detail"];
                    if let Some(id) = detail["read_report_id"].as_u64() {
                        text.push_str(&format!(
                            "  - GetFeature 0x{id:02X}（{}），{} 字节，尝试 {} 次，结果 {}\n",
                            detail["read_report_id_source"].as_str().unwrap_or("未知来源"),
                            detail["feature_len"],
                            detail["attempts_used"],
                            detail["failure_reason"]
                                .as_str()
                                .or_else(|| reading["status"].as_str())
                                .unwrap_or("未知")
                        ));
                    }
                    text.push_str(&format!(
                        "  - 状态={}，电量={}，{}\n",
                        reading["status"],
                        reading["percent"],
                        reading["message"].as_str().unwrap_or("").replace(['\r', '\n'], " ")
                    ));
                }
            }
        }
    }
    text.push_str("\n完整原始证据、错误码、传输和候选协议见同名 JSON。尚需用户确认实际电量；本工具不写配置、不退出其他软件。\n");
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn markdown_keeps_unverified_decode_and_baseline_visible() {
        let report = json!({"tool_version":"1.0.0","analysis_status":"decoded_unverified","findings":[],
            "attempts":[{"source":{"recipe":"fixture"},"candidate_read":false,
            "freshness_check":{"state":"unverified","decoded_read":true,"repeatable_decode":true,"successful_query_writes":2,"baseline_equals_response":true,"query_dependency_observed":false,"reason":"不能排除旧数据","next_step":"请用户手动唤醒"},
            "readings":[{"status":"ok","percent":73,"detail":{"read_report_id":3,"read_report_id_source":"response.report_id","feature_len":4,"attempts_used":2}}],
            "baseline":{"status":"ok","percent":73,"detail":{"raw":"03 00 49 00"}}}]});
        let text = markdown(&report);
        for required in [
            "candidate_read=false",
            "unverified",
            "不能排除旧数据",
            "查询前无发送对照",
            "03 00 49 00",
            "GetFeature 0x03（response.report_id），4 字节，尝试 2 次",
            "请用户手动唤醒",
        ] {
            assert!(text.contains(required), "missing {required}");
        }
    }
    #[test]
    fn only_share_errors_are_classed_as_sharing_conflicts() {
        assert!(classify_code(Some(32)).contains("sharing_conflict"));
        for code in [0, 5, 87, 258, 1460, 1167] {
            assert!(!classify_code(Some(code)).contains("sharing_conflict"));
        }
        assert!(classify_code(Some(5)).contains("owner_unknown"));
    }
    #[test]
    fn all_three_brands_have_model_routes_and_controller_limits() {
        for vid in [0x046D, 0x0B05, 0x1532] {
            let guide = brand_guide(vid, 6934);
            assert!(!guide["sources"].as_array().is_none_or(Vec::is_empty));
            assert!(guide["gamepad_note"].as_str().unwrap_or("").contains("XInput"));
        }
    }

    fn interface(vid: u16, pid: u16) -> HidInterface {
        HidInterface {
            path: "fixture".to_owned(),
            vendor_id: vid,
            product_id: pid,
            product: "fixture".to_owned(),
            manufacturer: String::new(),
            serial: String::new(),
            usage_page: 0xFF00,
            usage: 1,
            input_len: 65,
            output_len: 65,
            feature_len: 0,
            interface_number: 2,
        }
    }

    #[test]
    fn asus_recipes_require_exact_pid_and_declared_unambiguous_ids() {
        let ids = ReportIds { input: vec![3], output: vec![3], feature: vec![] };
        let mut item = interface(0x0B05, 6934);
        let recipes = automatic_profiles(&item, &ids);
        assert_eq!(recipes.len(), 1);
        let profile = &recipes[0].0;
        let bytes = crate::protocol::parse_hex(&profile.request.bytes_hex).unwrap_or_default();
        assert_eq!(&bytes[..5], &[3, 18, 7, 0, 0]);
        assert_eq!(bytes.len(), 65);
        assert_eq!(profile.response.battery_offset, 5);
        assert!(crate::profiles::validate_profile(profile).is_empty());
        let mut response = vec![0; 65];
        response[..5].copy_from_slice(&[3, 18, 7, 0, 0]);
        response[5] = 73;
        assert_eq!(crate::protocol::decode_generic_response(profile, &response).percent, Some(73));
        response[2] = 1;
        assert_eq!(crate::protocol::decode_generic_response(profile, &response).percent, None);
        item.product_id = 6787;
        let keyboard = automatic_profiles(&item, &ids);
        assert_eq!(keyboard[0].0.response.battery_offset, 6);
        item.product_id = 1234;
        assert!(automatic_profiles(&item, &ids).is_empty());
        item.product_id = 6934;
        assert!(automatic_profiles(&item, &ReportIds { input: vec![3], output: vec![3, 4], feature: vec![] }).is_empty());
        item.usage_page = 1;
        assert!(automatic_profiles(&item, &ids).is_empty());
    }

    #[test]
    fn vendor_identity_alone_never_triggers_a_private_query() {
        assert_eq!(brand_guide(0x1038, 1)["brand"], "SteelSeries");
        for vid in [0x046D, 0x0B05, 0x1532, 0x1038, 0x1b1c] {
            assert!(automatic_profiles(&interface(vid, 6934), &ReportIds::default()).is_empty());
        }
        let ids = ReportIds { input: vec![0x10, 0x11], output: vec![0x10], feature: vec![] };
        assert_eq!(automatic_profiles(&interface(0x046D, 0xC548), &ids)[0].0.protocol, "logitech_hidpp");
    }
}
