//! Strict admission for external JSON. Loading existing config remains tolerant.
use super::*;

pub(crate) const QUERY_BUDGET_MS: u64 = 15_000;

pub(crate) fn transfer_modes(p: &DeviceProfile) -> (&str, &str) {
    match p.protocol.as_str() {
        "hid_feature" => ("feature", "feature"),
        "hid_exchange" => (&p.request.write, &p.request.read),
        "hid_event" if p.request.bytes_hex.trim().is_empty() => ("none", "input"),
        _ => ("output", "input"),
    }
}

pub(crate) fn private_query(p: &DeviceProfile) -> bool {
    p.protocol != "logitech_hidpp" && transfer_modes(p).0 != "none"
}

pub(crate) fn last_response_offset(p: &DeviceProfile) -> i32 {
    let r = &p.response;
    (r.battery_offset + i32::from(r.battery_bytes.max(1)) - 1)
        .max(r.valid_offset)
        .max(r.online_offset)
        .max(r.charging_offset)
        .max(
            r.match_bytes
                .iter()
                .chain(&r.busy_bytes)
                .chain(&r.offline_bytes)
                .chain(r.offline_any.iter().flatten())
                .map(|rule| rule.offset)
                .max()
                .unwrap_or(-1),
        )
}

pub(crate) fn exchange_attempts(p: &DeviceProfile) -> u8 {
    match p.protocol.as_str() {
        "hid_exchange" | "hid_feature" | "hid_output_input" => p.request.attempts,
        _ => 1,
    }
}

// Bound planned waits before any write, including pauses between attempts.
pub(crate) fn query_budget(p: &DeviceProfile) -> std::result::Result<u64, String> {
    let q = &p.request;
    let (write, read) = transfer_modes(p);
    let count = u64::from(exchange_attempts(p));
    if !(1..=u64::from(MAX_EXCHANGE_ATTEMPTS)).contains(&count) {
        return Err(format!("request.attempts 必须在 1..={MAX_EXCHANGE_ATTEMPTS}"));
    }
    let settle = if write == "none" { 0 } else { u64::from(q.settle_ms) };
    let listen = if read == "feature" { 0 } else { u64::from(q.timeout_ms) };
    let total = (settle + listen) * count + u64::from(q.interval_ms) * (count - 1);
    if total > QUERY_BUDGET_MS {
        return Err(format!(
            "单轮等待 {total} ms 超过 {QUERY_BUDGET_MS} ms，请减少 attempts、timeout_ms、settle_ms 或 interval_ms"
        ));
    }
    Ok(total)
}

/// Warn when an unsolicited notification could share the configured response identity.
pub fn identity_warning(p: &DeviceProfile) -> Option<&'static str> {
    if !private_query(p) || transfer_modes(p).1 == "feature" {
        return None;
    }
    let mut ids = p
        .response
        .match_bytes
        .iter()
        .filter(|r| r.offset > 0 && r.mask != 0)
        .map(|r| r.offset);
    let first = ids.next();
    if ids.any(|n| Some(n) != first) {
        return None;
    }
    Some("响应身份校验较弱，通知包可能被误读。请按响应证据用 match_bytes 匹配命令和子命令，勿照抄请求。")
}

/// Nonblocking advice shared by the editor, CLI and failure report.
pub fn protocol_warnings(p: &DeviceProfile) -> Vec<&'static str> {
    if p.protocol == "logitech_hidpp" {
        return Vec::new();
    }
    let mut notes = Vec::new();
    if identity_warning(p).is_some() {
        notes.push("响应身份校验较弱，请用 match_bytes 核对命令和子命令。");
    }
    let r = &p.response;
    if r.match_bytes.iter().any(|id| {
        id.offset == r.valid_offset && r.valid_equals >= 0
            || r.busy_bytes
                .iter()
                .chain(&r.offline_bytes)
                .chain(r.offline_any.iter().flatten())
                .any(|state| id.offset == state.offset && id.mask & state.mask != 0)
    }) {
        notes.push("身份与状态检查共用字节，请核对掩码，避免过滤忙或离线响应。");
    }
    let width = if r.battery_bytes == 1 { 255u16 } else { 65535 };
    let mask = if r.battery_mask == 0 { width } else { width & r.battery_mask };
    let max = mask >> r.battery_shift.min(15);
    let scaled = f64::from(max) * r.battery_scale + f64::from(r.battery_adjust);
    let upper = if r.battery_round == "floor" {
        scaled.floor()
    } else {
        scaled.round()
    };
    if (r.battery_scale != 1.0 || r.battery_adjust != 0) && upper > 100.0 {
        notes.push("按字段位宽换算可能超过 100%，请核对实际范围、掩码和比例。");
    }
    if matches!(transfer_modes(p).1, "feature" | "both") && p.request.read_report_id.is_none() && r.report_id < 0 {
        notes.push("GetFeature 默认请求 ID 0，请核对设备声明的 Feature ID。");
    }
    if p.match_.vid == 0x1532 && matches!(p.match_.pid, 0x00be | 0x00bf) {
        notes.push("有线 00BE 和接收器 00BF 需分别验证，可复用协议。");
    }
    notes
}

// Two conjunctions are mutually exclusive iff they disagree on a shared bit.
fn conflict(a: &[ResponseByteMatch], b: &[ResponseByteMatch]) -> bool {
    a.iter().any(|x| {
        b.iter()
            .any(|y| x.offset == y.offset && (x.value ^ y.value) & x.mask & y.mask != 0)
    })
}

fn check_patterns(r: &ResponseConfig) -> std::result::Result<(), String> {
    let max_raw = if r.battery_bytes == 1 { 255 } else { 65535 };
    if r.invalid_raw.len() > 32 || r.invalid_raw.iter().any(|v| !(0..=max_raw).contains(v)) {
        return Err(format!("invalid_raw 最多 32 项，原值必须在 0..={max_raw}"));
    }
    if r.offline_any.len() > 16 || r.offline_any.iter().any(Vec::is_empty) {
        return Err("offline_any 最多 16 组非空规则，offline_bytes 中仅一项可用 values（1–16 个值）替代 value".into());
    }
    for (name, rules) in [
        ("match_bytes", &r.match_bytes),
        ("busy_bytes", &r.busy_bytes),
        ("offline_bytes", &r.offline_bytes),
    ]
    .into_iter()
    .chain(r.offline_any.iter().map(|g| ("offline_any", g)))
    {
        if rules.len() > 32
            || rules.iter().any(|rule| {
                !(0..=1023).contains(&rule.offset)
                    || !(1..=255).contains(&rule.mask)
                    || !(0..=255).contains(&rule.value)
                    || rule.value & !rule.mask != 0
            })
        {
            return Err(format!("response.{name} 最多 32 项，请检查偏移、掩码及匹配值"));
        }
        if conflict(rules, rules)
            || conflict(rules, &r.match_bytes)
            || rules
                .iter()
                .any(|rule| rule.offset == 0 && r.report_id >= 0 && r.report_id & rule.mask != rule.value)
        {
            return Err(format!(
                "response.{name} 与其他条件冲突。match_bytes 只匹配固定身份，成功状态请用 valid_offset / valid_equals。"
            ));
        }
    }
    if (!r.busy_bytes.is_empty() || !r.offline_bytes.is_empty() || !r.offline_any.is_empty())
        && r.report_id < 0
        && r.match_bytes.is_empty()
    {
        return Err("配置 busy_bytes 或 offline_bytes 前请用 report_id 或 match_bytes 确认响应身份".into());
    }
    if !r.busy_bytes.is_empty()
        && std::iter::once(&r.offline_bytes)
            .chain(&r.offline_any)
            .any(|g| !g.is_empty() && !conflict(&r.busy_bytes, g))
    {
        return Err("busy_bytes 和 offline_bytes 可能同时匹配，请设置互斥条件".into());
    }
    Ok(())
}

// Known multiplexed receiver: 12 08 notifications carry a plausible percent at
// the same offset. Never infer a response header from arbitrary request bytes.
pub(crate) fn check_response_identity(p: &DeviceProfile) -> std::result::Result<(), String> {
    check_patterns(&p.response)?;
    if (p.match_.vid, p.match_.pid) == (0x0b05, 0x1a94)
        && transfer_modes(p).0 == "output"
        && transfer_modes(p).1 != "feature"
        && crate::protocol::parse_hex(&p.request.bytes_hex).is_ok_and(|v| v.starts_with(&[0, 0x12, 7]))
    {
        let exact = |offset, value| {
            p.response
                .match_bytes
                .iter()
                .any(|r| r.offset == offset && r.mask == 255 && r.value == value)
        };
        if !(p.response.report_id == 0 || exact(0, 0)) || !exact(1, 18) || !exact(2, 7) {
            return Err("此接收器的通知会与电量回包混淆。请设置 response.report_id=0，match_bytes 完整匹配 offset 1=18、2=7（mask=255）。".into());
        }
    }
    Ok(())
}

/// Reject malformed fields before normalize_profile can clamp them or widen a target.
pub(crate) fn check_import(value: &Value) -> std::result::Result<(), String> {
    let obj = value.as_object().ok_or("协议 JSON 顶层必须是对象")?;
    if obj.contains_key("alternate_protocol") {
        return Err("备用连接请在设备编辑页单独试读并绑定，不能随协议导入".into());
    }
    let protocol = obj
        .get("protocol")
        .and_then(Value::as_str)
        .ok_or("缺少 protocol 或其值不是字符串")?;
    if !SUPPORTED_PROTOCOLS.contains(&protocol) {
        return Err(format!("不支持的协议：{protocol}"));
    }
    for name in ["match", "request", "response"] {
        if obj.get(name).is_some_and(|v| !v.is_object()) {
            return Err(format!("{name} 必须是对象"));
        }
    }
    for (section, fields) in [
        (
            "match",
            &[
                ("vid", 1, 65535),
                ("pid", 1, 65535),
                ("interface_number", -1, 255),
                ("usage_page", 0, 65535),
                ("usage", 0, 65535),
                ("input_len", 0, 4096),
                ("output_len", 0, 4096),
                ("feature_len", 0, 4096),
            ][..],
        ),
        (
            "request",
            &[
                ("timeout_ms", 50, 10000),
                ("settle_ms", 0, 5000),
                ("interval_ms", 0, 5000),
                ("attempts", 1, i64::from(MAX_EXCHANGE_ATTEMPTS)),
                ("read_len", 0, 4096),
                ("feature_len", 0, 4096),
                ("read_report_id", 0, 255),
                ("device_index", 1, 255),
                ("cmd", 0, 255),
            ],
        ),
        (
            "response",
            &[
                ("report_id", -1, 255),
                ("battery_offset", -1, 1023),
                ("battery_bytes", 1, 2),
                ("battery_mask", 0, 65535),
                ("battery_shift", 0, 15),
                ("battery_adjust", -10000, 10000),
                ("valid_offset", -1, 1023),
                ("valid_equals", -1, 255),
                ("online_offset", -1, 1023),
                ("online_equals", -1, 255),
                ("charging_offset", -1, 1023),
                ("charging_mask", 0, 255),
                ("charging_equals", 0, 255),
            ],
        ),
    ] {
        for &(field, min, max) in fields {
            let Some(raw) = value[section].get(field) else { continue };
            if raw.is_null() && matches!(field, "usage_page" | "usage" | "cmd" | "read_report_id" | "device_index") {
                continue;
            }
            if !parse_int(raw).is_some_and(|n| (min..=max).contains(&n)) {
                return Err(format!("{section}.{field} 必须为 {min}..={max} 的整数"));
            }
        }
    }
    if let Some(response) = value["response"].as_object() {
        if response.contains_key("battery_scale") && !float(response, "battery_scale", f64::NAN).is_finite() {
            return Err("response.battery_scale 必须是有效数字".into());
        }
        if response.get("battery_endian").is_some_and(|v| {
            v.as_str()
                .is_none_or(|s| !matches!(s.to_ascii_lowercase().as_str(), "le" | "be"))
        }) {
            return Err("response.battery_endian 必须是 le 或 be".into());
        }
        if response
            .get("battery_round")
            .is_some_and(|v| !matches!(v.as_str(), Some("round" | "floor")))
        {
            return Err("response.battery_round 必须是 round 或 floor".into());
        }
    }
    if value["match"].get("vid").is_none() || value["match"].get("pid").is_none() {
        return Err("请明确填写 match.vid 和 match.pid".into());
    }
    if value["request"].get("bytes_hex").is_some_and(|v| !v.is_string()) {
        return Err("request.bytes_hex 必须是字符串".into());
    }
    if value["request"]
        .get("output_method")
        .is_some_and(|v| !matches!(v.as_str(), Some("control" | "interrupt")))
    {
        return Err("request.output_method 必须为字符串 control 或 interrupt".into());
    }
    if value["request"].get("input_before_output").is_some_and(|v| !v.is_boolean()) {
        return Err("request.input_before_output 必须为布尔值 true 或 false".into());
    }
    if value["match"]
        .get("product_contains")
        .is_some_and(|v| v.as_str().is_none_or(|s| s.chars().count() > 80))
    {
        return Err("match.product_contains 必须是 80 字符以内的字符串".into());
    }
    Ok(())
}

/// Import only protocol fields into a local identity. Validate the composed device before use.
pub fn import_protocol(seed: &DeviceProfile, value: &Value) -> std::result::Result<DeviceProfile, String> {
    check_import(value)?;
    if value["protocol"] != "logitech_hidpp" && value["response"].get("battery_offset").is_none() {
        return Err("缺少 response.battery_offset，不能猜测电量位置".into());
    }
    let parsed = normalize_profile(value, Some(&seed.key), Some(seed.uid));
    let mut result = seed.clone();
    result.protocol = parsed.protocol;
    result.match_ = parsed.match_;
    result.request = parsed.request;
    result.response = parsed.response;
    check_response_identity(&result)?;
    query_budget(&result)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn candidate() -> Value {
        json!({"protocol":"hid_exchange","match":{"vid":"0x1234","pid":1},
            "request":{"write":"output","read":"input","bytes_hex":"00 12 07"},
            "response":{"report_id":0,"battery_offset":5,"valid_offset":1,"valid_equals":18}})
    }
    #[test]
    fn missing_protocol_and_invalid_fields_are_rejected_before_defaults() {
        let seed = custom_profile("test", "Test", 5);
        let mut v = candidate();
        if let Some(obj) = v.as_object_mut() {
            obj.remove("protocol");
        }
        assert_eq!(normalize_profile(&v, None, None).protocol, "hid_feature");
        assert!(import_protocol(&seed, &v).is_err());
        for invalid in [Value::Null, json!(1), json!("hid_exchagne"), json!("")] {
            v["protocol"] = invalid;
            assert!(import_protocol(&seed, &v).is_err());
        }
        for (key, value) in [
            ("timeout_ms", json!(10001)),
            ("timeout_ms", json!("bad")),
            ("attempts", json!(0)),
            ("attempts", json!(99)),
            ("settle_ms", json!(-1)),
            ("interval_ms", json!(5001)),
            ("read_report_id", json!(256)),
            ("output_method", json!(null)),
            ("output_method", json!(false)),
            ("output_method", json!("auto")),
            ("input_before_output", json!("true")),
            ("input_before_output", json!(1)),
            ("input_before_output", json!(null)),
        ] {
            let mut v = candidate();
            v["request"][key] = value;
            assert!(import_protocol(&seed, &v).is_err_and(|e| e.contains(key)));
        }
        let mut v = candidate();
        v["request"]["timeout_ms"] = json!(10000);
        v["request"]["attempts"] = json!(2);
        assert!(import_protocol(&seed, &v).is_err_and(|e| e.contains("15000")));
        v["request"]["attempts"] = json!(1);
        v["match"]["usage_page"] = json!("wrong");
        assert!(import_protocol(&seed, &v).is_err());
    }
    #[test]
    fn transport_settings_require_an_applicable_query() {
        let mut p = normalize_profile(&candidate(), None, None);
        p.request.output_method = "interrupt".into();
        p.request.input_before_output = true;
        for protocol in ["hid_feature", "logitech_hidpp", "hid_event", "hid_exchange"] {
            p.protocol = protocol.into();
            p.request.bytes_hex.clear();
            p.request.write = "none".into();
            let problems = validate_profile(&p).join(" ");
            assert!(problems.contains("output_method") && problems.contains("input_before_output"), "{protocol}");
        }
    }

    #[test]
    fn import_keeps_local_identity_and_warns_for_weak_input() -> std::result::Result<(), String> {
        let mut seed = custom_profile("test", "Keep", 5);
        seed.icon = "mouse".into();
        seed.request.bytes_hex = "00 FF".into();
        let mut v = candidate();
        v["key"] = json!("other");
        v["name"] = json!("Other");
        v["icon"] = json!("keyboard");
        let p = import_protocol(&seed, &v)?;
        assert_eq!(p.key, seed.key);
        assert_eq!(p.name, seed.name);
        assert_eq!(p.icon, seed.icon);
        assert_eq!(p.request.bytes_hex, "00 12 07");
        assert!(private_query(&p));
        assert!(identity_warning(&p).is_some());
        v["response"]["match_bytes"] = json!([{"offset":1,"mask":255,"value":18},{"offset":2,"mask":255,"value":7}]);
        assert!(identity_warning(&import_protocol(&seed, &v)?).is_none());
        v["request"] = json!({"write":"none","read":"input"});
        assert!(!private_query(&import_protocol(&seed, &v)?));
        Ok(())
    }

    #[test]
    fn legacy_presets_charge_every_settle_wait_and_interval() {
        let seed = custom_profile("test", "Keep", 5);
        for (protocol, settle) in [("hid_feature", 4000), ("hid_output_input", 3000)] {
            let mut v = candidate();
            v["protocol"] = json!(protocol);
            v["request"] = json!({"bytes_hex":"00 12 07","attempts":3,"settle_ms":settle,"interval_ms":1500,"timeout_ms":1000});
            assert!(import_protocol(&seed, &v).is_ok_and(|p| query_budget(&p) == Ok(15000)));
            v["request"]["interval_ms"] = json!(1501);
            assert!(import_protocol(&seed, &v).is_err_and(|e| e.contains("15002")));
        }
    }

    #[test]
    fn status_patterns_roundtrip_and_reject_ambiguous_or_unreachable_matches() -> std::result::Result<(), String> {
        let seed = custom_profile("test", "Test", 1);
        let mut v = candidate();
        v["response"]["match_bytes"] = json!([{"offset":1,"mask":255,"value":18}]);
        v["response"]["busy_bytes"] = json!([{"offset":2,"mask":15,"value":1}]);
        v["response"]["offline_bytes"] = json!([{"offset":2,"mask":15,"value":3}]);
        let p = import_protocol(&seed, &v)?;
        assert!(validate_profile(&p).is_empty());
        let exported = protocol_document(&p).map_err(|e| e.to_string())?;
        assert_eq!(import_protocol(&seed, &exported)?.response, p.response);
        for invalid in [
            json!([{"offset":2,"mask":1,"value":1}]),
            json!([{"offset":1,"value":19}]),
            json!([{"offset":2,"mask":0,"value":0}]),
            json!([{"offset":-1,"value":2}]),
            json!([{"offset":2,"mask":1,"value":2}]),
            json!([{}]),
            json!({}),
            Value::Null,
            json!(vec![json!({"offset":2,"value":3}); 33]),
        ] {
            let mut broken = v.clone();
            broken["response"]["offline_bytes"] = invalid;
            assert!(import_protocol(&seed, &broken).is_err());
        }
        v["response"]["offline_bytes"] = json!([{"offset":2,"value":3},{"offset":64,"value":9}]);
        v["match"]["input_len"] = json!(64);
        let p = import_protocol(&seed, &v)?;
        assert!(validate_profile(&p).iter().any(|e| e.contains("64")));
        Ok(())
    }

    #[test]
    fn multiple_offline_codes_and_sentinels_are_explicit_and_roundtrip() -> std::result::Result<(), String> {
        use crate::protocol::{decode_generic_response, ReadingStatus};
        let seed = custom_profile("test", "Test", 1);
        let mut v = candidate();
        v["response"] = json!({"battery_offset":3,"report_id":0,"match_bytes":[{"offset":2,"value":7}],
            "valid_offset":1,"valid_equals":2,"busy_bytes":[{"offset":1,"value":1}],
            "offline_bytes":[{"offset":1,"values":[3,4]},{"offset":2,"value":7}],
            "invalid_raw":[255],"battery_scale":100.0/255.0,"battery_round":"floor"});
        let p = import_protocol(&seed, &v)?;
        let exported = protocol_document(&p).map_err(|e| e.to_string())?;
        assert_eq!(import_protocol(&seed, &exported)?.response, p.response);
        for status in [3, 4] {
            assert_eq!(decode_generic_response(&p, &[0, status, 7]).status, ReadingStatus::Offline);
            assert_eq!(decode_generic_response(&p, &[0, status, 8]).status, ReadingStatus::Error);
        }
        assert_eq!(decode_generic_response(&p, &[0, 2, 7, 255]).detail["failure_reason"], "invalid_raw");
        assert_eq!(decode_generic_response(&p, &[0, 2, 7, 0]).percent, Some(0));
        assert_eq!(decode_generic_response(&p, &[0, 2, 7, 193]).percent, Some(75));
        let mut no_sentinel = p.clone();
        no_sentinel.response.invalid_raw.clear();
        assert_eq!(decode_generic_response(&no_sentinel, &[0, 2, 7, 255]).percent, Some(100));
        for bad in [json!([]), json!([1, 3]), json!([256]), json!(null), json!([3, "bad"])] {
            let mut invalid = v.clone();
            invalid["response"]["offline_bytes"][0]["values"] = bad;
            assert!(import_protocol(&seed, &invalid).is_err());
        }
        for bad in [json!([-1]), json!([256]), json!(false), json!(null)] {
            v["response"]["invalid_raw"] = bad;
            assert!(import_protocol(&seed, &v).is_err());
        }
        Ok(())
    }

    #[test]
    fn advice_is_nonblocking_and_accounts_for_masked_ranges() -> std::result::Result<(), String> {
        let seed = custom_profile("test", "Test", 1);
        let mut v = candidate();
        v["response"]["match_bytes"] = json!([{"offset":1,"value":18}]);
        v["response"]["battery_scale"] = json!(2);
        let mut p = import_protocol(&seed, &v)?;
        assert!(validate_profile(&p).is_empty());
        let notes = protocol_warnings(&p).join(" ");
        assert!(notes.contains("身份与状态") && notes.contains("100%"));
        p.response.battery_mask = 31;
        assert!(!protocol_warnings(&p).join(" ").contains("100%"));
        p.response.battery_scale = 3.25;
        p.response.battery_round = "round".into();
        assert!(protocol_warnings(&p).join(" ").contains("100%"));
        p.response.battery_round = "floor".into();
        assert!(!protocol_warnings(&p).join(" ").contains("100%"));
        v["alternate_protocol"] = candidate();
        assert!(import_protocol(&seed, &v).is_err());
        Ok(())
    }

    #[test]
    fn response_offsets_are_checked_against_read_direction() {
        let mut v = candidate();
        v["match"]["input_len"] = json!(5);
        v["match"]["output_len"] = json!(65);
        let p = normalize_profile(&v, Some("probe"), Some(1));
        assert!(validate_profile(&p).iter().any(|s| s.contains("input")));
    }
}
