//! Agent CLI analysis. One executable, no subprocess helpers or cloud service.
use crate::battery::{interface_lock_key, BatteryReader, HidBackend, HidDevice, HidInterface, HidLock, OpenOptions};
use crate::config::ConfigStore;
use crate::descriptor::profile_from_standard_battery;
use crate::diagnostics::{automatic_profiles, brand_guide, brand_name, classify_code, markdown};
use crate::error::{BatteryTrayError, Result};
use crate::platform::hid::{
    access_probe, enumerate_hid_diagnostics, report_ids, standard_battery_fields, transport_evidence, usb_inventory,
    DiagnosticHidBackend,
};
use crate::profiles::{normalize_profile, protocol_document, validate_profile, DeviceProfile};
use crate::protocol::{hex_dump, response_matches, Reading, ReadingStatus};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct AnalyzeOptions {
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub mi: Option<i16>,
    pub device_id: Option<String>,
    pub interface_id: Option<String>,
    pub passive_only: bool,
    pub protocol: Option<Value>,
    pub evidence: Option<Value>,
    pub raw_only: bool,
    pub feature_id: Option<u8>,
    pub listen_ms: u32,
    pub budget_ms: u32,
    pub output_method: Option<String>,
    pub input_interface_ids: Vec<String>,
}

fn error_record(stage: &str, error: &BatteryTrayError) -> Value {
    json!({"stage":stage,"ok":false,"win32_code":error.win32_code(),"classification":classify_code(error.win32_code()),"error":error.to_string()})
}

fn scope_matches(profile: &DeviceProfile, item: &HidInterface) -> bool {
    let rules = &profile.match_;
    rules.vid == item.vendor_id
        && rules.pid == item.product_id
        && (rules.interface_number < 0 || rules.interface_number == item.interface_number)
        && rules.usage_page.is_none_or(|value| value == item.usage_page)
        && rules.usage.is_none_or(|value| value == item.usage)
        && (rules.input_len == 0 || rules.input_len == item.input_len)
        && (rules.output_len == 0 || rules.output_len == item.output_len)
        && (rules.feature_len == 0 || rules.feature_len == item.feature_len)
        && (rules.product_contains.is_empty() || item.product.to_lowercase().contains(&rules.product_contains.to_lowercase()))
}

type Trace = Arc<Mutex<Vec<Value>>>;
fn push_trace(trace: &Trace, value: Value) {
    if let Ok(mut trace) = trace.lock() {
        if trace.len() < 96 {
            trace.push(value);
        }
    }
}

struct RecordedDevice {
    output_len: u16,
    feature_len: u16,
    inner: Box<dyn HidDevice>,
    trace: Trace,
    profile: DeviceProfile,
}
impl RecordedDevice {
    fn record(&self, operation: &str, started: Instant, bytes: Option<&[u8]>, ok: bool) {
        let raw = bytes.filter(|bytes| operation != "input" || response_matches(&self.profile, bytes));
        let mut event = json!({"operation":operation,"ok":ok,"elapsed_ms":started.elapsed().as_millis() as u64,
            "win32_code":self.inner.last_error(),"classification":classify_code(Some(self.inner.last_error())),
            "hex":raw.map(|bytes| hex_dump(&bytes[..bytes.len().min(4096)])),"length":bytes.map(<[u8]>::len),"raw_omitted_unmatched_input":bytes.is_some() && raw.is_none()});
        if matches!(operation, "output" | "output_interrupt") {
            let provided = bytes.map_or(0, <[u8]>::len);
            let declared = usize::from(self.output_len);
            let rejected = declared > 0 && provided > declared;
            event["declared_output_length"] = declared.into();
            event["buffer_length"] = if rejected {
                Value::Null
            } else {
                provided.max(declared).into()
            };
            event["local_length_rejection"] = rejected.into();
            if !rejected {
                let size = provided.max(declared);
                let mut prepared = vec![0; size.min(4096)];
                if let Some(bytes) = bytes {
                    let copied = bytes.len().min(prepared.len());
                    prepared[..copied].copy_from_slice(&bytes[..copied]);
                }
                event["prepared_buffer_hex"] = hex_dump(&prepared).into();
                event["prepared_buffer_truncated"] = (size > prepared.len()).into();
            }
            event["windows_diagnostic_output_route"] = if operation == "output_interrupt" {
                "overlapped WriteFile"
            } else {
                "DeviceIoControl(IOCTL_HID_SET_OUTPUT_REPORT); no synchronous WriteFile fallback"
            }
            .into();
        }
        push_trace(&self.trace, event);
    }
}
impl HidDevice for RecordedDevice {
    fn prepare_input(&mut self) -> Result<()> {
        let start = Instant::now();
        let result = self.inner.prepare_input();
        self.record("arm_input", start, None, result.is_ok());
        result
    }
    fn write_interrupt(&mut self, bytes: &[u8]) -> Result<bool> {
        let start = Instant::now();
        let result = self.inner.write_interrupt(bytes);
        self.record("output_interrupt", start, Some(bytes), matches!(result, Ok(true)));
        result
    }
    fn set_feature(&mut self, bytes: &[u8]) -> Result<bool> {
        let start = Instant::now();
        let result = self.inner.set_feature(bytes);
        self.record("set_feature", start, Some(bytes), matches!(result, Ok(true)));
        result
    }
    fn get_feature(&mut self, length: Option<usize>, id: u8) -> Result<Option<Vec<u8>>> {
        let start = Instant::now();
        let result = self.inner.get_feature(length, id);
        self.record("get_feature", start, result.as_ref().ok().and_then(Option::as_deref), matches!(&result, Ok(Some(_))));
        let (_, source) = crate::battery::feature_selector(&self.profile);
        push_trace(
            &self.trace,
            json!({"operation":"get_feature_selector","report_id":id,"read_len":length,
            "read_report_id_source":source,"feature_len":length.unwrap_or(usize::from(self.feature_len))}),
        );
        result
    }
    fn write_output(&mut self, bytes: &[u8]) -> Result<bool> {
        let start = Instant::now();
        let result = self.inner.write_output(bytes);
        self.record("output", start, Some(bytes), matches!(result, Ok(true)));
        result
    }
    fn read_input(&mut self, timeout: u32) -> Result<Option<Vec<u8>>> {
        let start = Instant::now();
        let result = self.inner.read_input(timeout);
        self.record("input", start, result.as_ref().ok().and_then(Option::as_deref), matches!(&result, Ok(Some(_))));
        result
    }
    fn last_error(&self) -> u32 {
        self.inner.last_error()
    }
}

/// The reader cannot wander into a second identical unit during enumeration.
struct ScopedBackend<B> {
    inner: B,
    interface: HidInterface,
    profile: DeviceProfile,
    trace: Trace,
}
impl<B: HidBackend> HidBackend for ScopedBackend<B> {
    fn enumerate(&mut self) -> Result<Vec<HidInterface>> {
        Ok(vec![self.interface.clone()])
    }
    fn open(&mut self, interface: &HidInterface, options: OpenOptions) -> Result<Box<dyn HidDevice>> {
        if interface.path != self.interface.path {
            return Err(BatteryTrayError::Hid("诊断拒绝越过所选接口".to_owned()));
        }
        let start = Instant::now();
        match self.inner.open(interface, options) {
            Ok(inner) => {
                push_trace(
                    &self.trace,
                    json!({"operation":"open","ok":true,"write":options.write,"read":options.read,"elapsed_ms":start.elapsed().as_millis() as u64}),
                );
                Ok(Box::new(RecordedDevice {
                    inner,
                    output_len: self.interface.output_len,
                    feature_len: self.interface.feature_len,
                    trace: Arc::clone(&self.trace),
                    profile: self.profile.clone(),
                }))
            }
            Err(error) => {
                let mut record = error_record("open", &error);
                record["write"] = options.write.into();
                record["read"] = options.read.into();
                push_trace(&self.trace, record);
                Err(error)
            }
        }
    }
    fn lock(&mut self, key: &str, timeout: u32) -> Result<Option<Box<dyn HidLock>>> {
        let start = Instant::now();
        let result = self.inner.lock(key, timeout.min(1000));
        push_trace(
            &self.trace,
            json!({"operation":"lock","ok":matches!(&result,Ok(Some(_))),"elapsed_ms":start.elapsed().as_millis() as u64,"classification":if matches!(&result,Ok(None)) {"batterytray_internal_contention"} else {"internal_lock"},"error":result.as_ref().err().map(ToString::to_string)}),
        );
        result
    }
    fn duplicate(&self) -> Self {
        Self {
            inner: self.inner.duplicate(),
            interface: self.interface.clone(),
            profile: self.profile.clone(),
            trace: Arc::clone(&self.trace),
        }
    }
}

/// Capture just the user's single wizard trial. Do not run the extra
/// baseline or second verification read performed by --analyze.
pub(crate) fn wizard_read<B: HidBackend>(mut backend: B, profile: &DeviceProfile) -> (Reading, Value) {
    let interfaces = match backend.enumerate() {
        Ok(items) => items,
        Err(e) => {
            return (
                Reading::new(profile, None, ReadingStatus::Error, format!("枚举失败：{e}")),
                json!({"reason":"enumeration_failed"}),
            )
        }
    };
    let interface = match crate::battery::select_interface(profile, &interfaces) {
        Ok(Some(item)) => item,
        Ok(None) => {
            return (
                Reading::new(profile, None, ReadingStatus::NotFound, "未找到匹配接口，请核对连接模式与 PID"),
                json!({"reason":"not_found"}),
            )
        }
        Err(e) => {
            return (
                Reading::new(profile, None, ReadingStatus::Error, e.clone()),
                json!({"reason":"interface_selection","hint":e}),
            )
        }
    };
    let trace = Trace::default();
    let scoped = ScopedBackend { inner: backend, interface: interface.clone(), profile: profile.clone(), trace: trace.clone() };
    let reading = BatteryReader::new(scoped, ConfigStore::from_env()).read_profile(profile);
    let events = trace.lock().unwrap_or_else(|e| e.into_inner());
    let mut wire = Vec::new();
    for event in events.iter() {
        let op = event["operation"].as_str().unwrap_or_default();
        if !matches!(op, "input" | "get_feature" | "set_feature" | "output" | "output_interrupt" | "arm_input") {
            continue;
        }
        if op == "input"
            && (event["hex"].is_null()
                || interface.usage_page < 0xff00
                || if profile.protocol == "logitech_hidpp" {
                    !reading
                        .detail
                        .get("exchanges")
                        .and_then(Value::as_array)
                        .is_some_and(|exchanges| exchanges.iter().any(|x| x["received_hex"] == event["hex"]))
                } else {
                    profile.response.match_bytes.is_empty()
                })
        {
            continue;
        }
        let hex = if event["ok"] != true {
            Value::Null
        } else if matches!(op, "output" | "output_interrupt") {
            event["prepared_buffer_hex"].clone()
        } else if op == "set_feature" {
            let mut bytes = crate::protocol::parse_hex(&profile.request.bytes_hex).unwrap_or_default();
            bytes.resize(bytes.len().max(usize::from(interface.feature_len)).min(4096), 0);
            hex_dump(&bytes).into()
        } else {
            event["hex"].clone()
        };
        wire.push(json!({"operation":op,"ok":event["ok"],"hex":hex,"win32_code":event["win32_code"]}));
    }
    let evidence = json!({"interface":{"vid":interface.vendor_id,"pid":interface.product_id,"mi":interface.interface_number,
        "usage_page":interface.usage_page,"usage":interface.usage,"input_len":interface.input_len,
        "output_len":interface.output_len,"feature_len":interface.feature_len},
        "wire":wire,"trace_limit_reached":events.len()>=96});
    (reading, evidence)
}

pub(crate) fn decoded_reading(reading: &Reading) -> bool {
    matches!(reading.status, ReadingStatus::Ok | ReadingStatus::Charging)
        && reading.percent.is_some_and(|percent| percent <= 100)
        && reading.detail.get("cached") != Some(&Value::Bool(true))
        && reading.detail.get("matched") != Some(&Value::Bool(false))
}

/// Host I/O completion, repeated values and static response identity cannot
/// establish when the receiver obtained telemetry from the downstream device.
/// No supported adapter currently exposes a device-sample freshness proof.
pub(crate) fn freshness_check(readings: &[Reading], wire: &[Value], baseline: Option<&Reading>) -> Value {
    let decoded = readings.iter().any(decoded_reading);
    let repeated = readings.len() == 2
        && readings.iter().all(decoded_reading)
        && readings[0]
            .percent
            .zip(readings[1].percent)
            .is_some_and(|(a, b)| a.abs_diff(b) <= 2);
    let writes = wire
        .iter()
        .filter(|event| {
            matches!(event["operation"].as_str(), Some("set_feature" | "output" | "output_interrupt")) && event["ok"] == true
        })
        .count();
    let raw = |reading: &Reading| {
        reading
            .detail
            .get("raw")
            .and_then(Value::as_str)
            .filter(|raw| !raw.is_empty())
            .map(str::to_owned)
    };
    let identical = if readings.len() == 2 {
        raw(&readings[0]).zip(raw(&readings[1])).map(|(a, b)| a == b)
    } else {
        None
    };
    let baseline_equal = baseline
        .and_then(raw)
        .zip(readings.first().and_then(raw))
        .map(|(a, b)| a == b);
    let dependency = repeated && writes >= readings.len() && baseline.is_some_and(|reading| !decoded_reading(reading));
    let mut risks = vec!["device_sample_freshness_not_proven"];
    if wire.is_empty() {
        risks.push("query_trace_not_collected");
    } else if writes == 0 {
        risks.push("no_explicit_query_observed");
    }
    if identical == Some(true) {
        risks.push("identical_responses_are_inconclusive");
    }
    if baseline_equal == Some(true) {
        risks.push("query_did_not_change_baseline");
    }
    json!({"state":if decoded {"unverified"} else {"no_valid_reading"},
        "freshness_verified":false,"decoded_read":decoded,"repeatability_checked":readings.len()==2,"repeatable_decode":repeated,
        "query_trace_available":!wire.is_empty(),"successful_query_writes":if wire.is_empty() {None} else {Some(writes)},"identical_responses":identical,"baseline_equals_response":baseline_equal,
        "query_dependency_observed":dependency,"software_cache_excluded":!readings.is_empty() && readings.iter().all(decoded_reading),
        "risk_factors":risks,"baseline_limitations":"对照不是清缓存或冷启动；托盘、厂商软件和接收器自身可能在两次调用之间更新状态。对照失败也可能只是通信失败；没有独立查询不代表协议必然需要写入。",
        "device_cache_excluded":false,"reconnect_test":"not_performed","cold_start_test":"not_performed",
        "reason":if decoded {"收到并解码了报文，但当前适配器没有设备采样新鲜度证明；相同/不同数值、静态身份匹配、查询发送成功均不能排除接收器旧数据。"} else {"没有有效的非软件缓存电量；离线、休眠、身份不符和访问失败均不能作为成功。"},
        "next_step":"保留官方必要查询；请用户手动唤醒后重测，并在用户自行重连/冷启动后重新枚举、保留新报告，对照官方实时电量或在线状态。程序重启不等于设备冷启动；禁止模拟输入、自动重置或为通过检查删除身份校验。"})
}

fn candidate_attempt<B: HidBackend>(backend: B, interface: &HidInterface, mut profile: DeviceProfile, source: Value) -> Value {
    let errors = validate_profile(&profile);
    if !errors.is_empty() {
        return json!({"source":source,"candidate_read":false,"decoded_read":false,"errors":errors});
    }
    let trace = Trace::default();
    let scoped =
        ScopedBackend { inner: backend, interface: interface.clone(), profile: profile.clone(), trace: Arc::clone(&trace) };
    // Only a Feature-only control can be sampled without sending or consuming
    // Input events. Keep this observation separate from the actual query runs.
    let baseline = if profile.protocol == "hid_feature"
        || (profile.protocol == "hid_exchange" && profile.request.write != "none" && profile.request.read == "feature")
    {
        let mut passive = profile.clone();
        passive.protocol = "hid_exchange".to_owned();
        passive.request.write = "none".to_owned();
        passive.request.read = "feature".to_owned();
        passive.request.bytes_hex.clear();
        passive.request.attempts = 1;
        push_trace(&trace, json!({"operation":"phase","phase":"before_query_no_send"}));
        Some(BatteryReader::new(scoped.duplicate(), ConfigStore::from_env()).read_profile(&passive))
    } else {
        None
    };
    let mut readings = Vec::new();
    for round in 1..=2 {
        push_trace(&trace, json!({"operation":"phase","phase":"query_read","round":round,"new_reader":true}));
        // Independent reader/handle lifetime avoids reusing our own cache. It
        // deliberately makes no claim about receiver or driver-side caches.
        let reading = BatteryReader::new(scoped.duplicate(), ConfigStore::from_env()).read_profile(&profile);
        let decoded = decoded_reading(&reading);
        if let Some(index) = reading.detail.get("device_index").and_then(Value::as_i64) {
            profile.request.device_index = i32::try_from(index).ok();
        }
        readings.push(reading);
        if !decoded {
            break;
        }
    }
    let wire = trace.lock().map(|trace| trace.clone()).unwrap_or_default();
    let check = freshness_check(&readings, &wire, baseline.as_ref());
    json!({"source":source,"candidate_read":check["freshness_verified"],"decoded_read":check["decoded_read"],
        "requires_user_confirmation":true,"protocol":protocol_document(&profile).ok(),"warnings":crate::profiles::protocol_warnings(&profile),"freshness_check":check,
        "baseline":baseline,"baseline_skip_reason":if baseline.is_none() {Some("无可安全单独对照的 Feature 查询；不额外发送或消费 Input")} else {None},
        "readings":readings,"wire_trace":wire,"trace_limit":96,"trace_truncated":wire.len()>=96,
        "interpretation":"解码结果与设备数据新鲜度分开；新鲜度未证实时不标记 candidate_read、不自动添加。对照不相等也不能证明实时采样。"})
}

// Explicit raw diagnostic options override the candidate only for this capture.
// Extra input collections require all reads to be armed before sending.
fn raw_output_settings<'a>(options: &'a AnalyzeOptions, profile: &'a DeviceProfile) -> (&'a str, bool) {
    let method = options.output_method.as_deref().unwrap_or(&profile.request.output_method);
    let arm = options.output_method.is_some() || !options.input_interface_ids.is_empty() || profile.request.input_before_output;
    (method, arm)
}

/// Unknown battery offsets do not require fake decoding just to obtain bytes.
fn raw_attempt<B: HidBackend>(backend: B, interface: &HidInterface, profile: &DeviceProfile, source: Value) -> Value {
    let trace = Trace::default();
    let mut scoped =
        ScopedBackend { inner: backend, interface: interface.clone(), profile: profile.clone(), trace: Arc::clone(&trace) };
    let result = (|| -> Result<()> {
        let _lock = scoped
            .lock(&interface_lock_key(interface), 1000)?
            .ok_or_else(|| BatteryTrayError::Hid("本程序读锁等待超时".to_owned()))?;
        let request = &profile.request;
        let feature = matches!(request.read.as_str(), "feature" | "both");
        let input = matches!(request.read.as_str(), "input" | "both");
        let mut device = scoped.open(interface, OpenOptions { write: request.write != "none" || feature, read: input })?;
        let payload = crate::protocol::parse_hex(&request.bytes_hex)?;
        crate::battery::begin_exchange(profile, &mut *device, &payload).map_err(BatteryTrayError::Hid)?;
        if request.write != "none" {
            std::thread::sleep(Duration::from_millis(u64::from(request.settle_ms.min(200))))
        }
        if feature {
            let (id, _) = crate::battery::feature_selector(profile);
            let _response = device.get_feature((request.read_len > 0).then_some(usize::from(request.read_len)), id)?;
        }
        if input {
            let deadline = Instant::now() + Duration::from_millis(u64::from(request.timeout_ms.min(5000)));
            for _ in 0..8 {
                if Instant::now() >= deadline {
                    break;
                }
                let timeout = deadline.saturating_duration_since(Instant::now()).as_millis().max(1) as u32;
                if device.read_input(timeout)?.is_none() {
                    break;
                }
            }
        }
        Ok(())
    })();
    let wire = trace.lock().map(|items| items.clone()).unwrap_or_default();
    json!({"source":source,"raw_only":true,"candidate_read":false,"raw_exchange_completed":result.is_ok(),"error":result.err().map(|error|error.to_string()),"wire_trace":wire,
        "interpretation":"仅采集有依据的查询与响应；没有解码电量，没有生成可导入协议。流程完成不表示收到响应，须看 wire_trace。"})
}

fn interface_summary(item: &HidInterface) -> Value {
    let id = interface_lock_key(item).trim_start_matches("if-").to_owned();
    json!({"interface_id":id,"vid":item.vendor_id,"pid":item.product_id,"brand":brand_name(item.vendor_id),"product":item.product,
        "mi":item.interface_number,"usage_page":item.usage_page,"usage":item.usage,"input_len":item.input_len,"output_len":item.output_len,"feature_len":item.feature_len})
}

fn evidence_lock(interface: &HidInterface) -> Result<Option<Box<dyn HidLock>>> {
    DiagnosticHidBackend.lock(&interface_lock_key(interface), 1000)
}

fn collect_passive(
    interface: &HidInterface,
    ids: &crate::diagnostics::ReportIds,
    deadline: Instant,
    options: &AnalyzeOptions,
) -> Value {
    let _lock = match evidence_lock(interface) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            return json!({"classification":"batterytray_internal_contention","owner":"unknown BatteryTray reader","note":"内部互斥锁等待超时，不代表厂商驱动独占"})
        }
        Err(error) => return error_record("passive_lock", &error),
    };
    let mut feature = Vec::new();
    let mut input = Vec::new();
    let mut backend = DiagnosticHidBackend;
    if !ids.feature.is_empty() {
        match backend.open(interface, OpenOptions { write: true, read: false }) {
            Ok(mut device) => {
                for id in ids
                    .feature
                    .iter()
                    .filter(|id| options.feature_id.is_none_or(|wanted| wanted == **id))
                    .take(4)
                {
                    if Instant::now() >= deadline {
                        break;
                    }
                    let start = Instant::now();
                    let response = device.get_feature(None, *id);
                    feature.push(json!({"report_id":id,"ok":matches!(&response,Ok(Some(_))),"elapsed_ms":start.elapsed().as_millis() as u64,
                    "hex":response.as_ref().ok().and_then(Option::as_deref).map(|bytes|hex_dump(&bytes[..bytes.len().min(4096)])),"raw_length":response.as_ref().ok().and_then(Option::as_deref).map(<[u8]>::len),"raw_truncated":response.as_ref().ok().and_then(Option::as_deref).is_some_and(|bytes|bytes.len()>4096),"win32_code":device.last_error(),
                    "classification":classify_code(Some(device.last_error())),"error":response.err().map(|error|error.to_string())}));
                    if [32, 33, 121, 258, 1460].contains(&device.last_error()) {
                        break;
                    }
                }
            }
            Err(error) => feature.push(error_record("open_feature_read", &error)),
        }
    }
    // Do not collect ordinary typing, pointing, game buttons or microphone data.
    if interface.usage_page >= 0xFF00 && interface.input_len > 0 && Instant::now() < deadline {
        match backend.open(interface, OpenOptions { write: false, read: true }) {
            Ok(mut device) => {
                let until = deadline.min(
                    Instant::now()
                        + Duration::from_millis(u64::from(if options.listen_ms == 0 {
                            180
                        } else {
                            options.listen_ms.clamp(50, 5000)
                        })),
                );
                for _ in 0..8 {
                    if Instant::now() >= until {
                        break;
                    }
                    let remaining = until.saturating_duration_since(Instant::now()).as_millis().max(1) as u32;
                    let response = device.read_input(remaining);
                    input.push(json!({"ok":matches!(&response,Ok(Some(_))),"hex":response.as_ref().ok().and_then(Option::as_deref).map(|bytes|hex_dump(&bytes[..bytes.len().min(4096)])),
                        "raw_length":response.as_ref().ok().and_then(Option::as_deref).map(<[u8]>::len),"raw_truncated":response.as_ref().ok().and_then(Option::as_deref).is_some_and(|bytes|bytes.len()>4096),"win32_code":device.last_error(),"classification":classify_code(Some(device.last_error())),"error":response.as_ref().err().map(ToString::to_string)}));
                    if !matches!(response, Ok(Some(_))) {
                        break;
                    }
                }
            }
            Err(error) => input.push(error_record("open_input_read", &error)),
        }
    }
    json!({"feature_reads":feature,"vendor_input":input,"feature_id_limit":4,"input_report_limit":8,
        "note":"只读声明的 Feature ID，不猜解电量；只在厂商集合监听原始 Input，常规按键/鼠标/音频集合不做被动内容采集。"})
}

/// Complete evidence collection is successful even if no battery protocol works.
pub fn analyze(options: &AnalyzeOptions) -> Value {
    let start = Instant::now();
    let mut report = analyze_inner(options);
    report["elapsed_ms"] = (start.elapsed().as_millis() as u64).into();
    report["process_id"] = std::process::id().into();
    report["request"] = json!({"vid":options.vid,"pid":options.pid,"mi":options.mi,"device_id":options.device_id,"interface_id":options.interface_id,"passive_only":options.passive_only,"manual_protocol_supplied":options.protocol.is_some(),"evidence_supplied":options.evidence.is_some(),"raw_only":options.raw_only,"feature_id":options.feature_id,"listen_ms":options.listen_ms,"output_method":options.output_method,"input_interface_ids":options.input_interface_ids});
    report
}

fn analyze_inner(options: &AnalyzeOptions) -> Value {
    let started = Instant::now();
    let deadline = started
        + Duration::from_millis(u64::from(if options.budget_ms == 0 {
            20000
        } else {
            options.budget_ms.clamp(1000, 60000)
        }));
    let mut report = json!({"schema_version":1,"tool_version":env!("CARGO_PKG_VERSION"),"ok":true,"analysis_status":"inventory",
        "created_at":chrono::Local::now().to_rfc3339(),"os":std::env::consts::OS,"arch":std::env::consts::ARCH,
        "scope":"USB wired / USB 2.4GHz receiver; mouse, keyboard, headset, gamepad","wrote_config":false,"processes_stopped":false,
        "exclusive_owner":null,"requires_user_confirmation":true,"interfaces":[],"attempts":[],"findings":[],
        "report_semantics":"ok 仅表示生成诊断。decoded_read 仅表示解码到数值；freshness_check 未验证设备采样新鲜度时 candidate_read=false，不能声称当前电量读取成功。运行中的软件名单不是句柄所有者证据。"});
    if let Ok(exe) = std::env::current_exe().and_then(std::fs::read) {
        report["binary_sha256"] = format!("{:x}", Sha256::digest(&exe)).into();
    }
    report["analysis_revision"] = 4.into();
    if options.vid.is_some() {
        report["related_processes"] = related_processes();
        report["execution_context"] = execution_context();
    }
    let mut usb_truncated = false;
    let usb = match usb_inventory() {
        Ok(devices) => {
            usb_truncated = devices.len() >= 512;
            devices
                .into_iter()
                .filter(|item| {
                    options.vid.is_none_or(|vid| item["vid"].as_u64() == Some(u64::from(vid)))
                        && options.pid.is_none_or(|pid| item["pid"].as_u64() == Some(u64::from(pid)))
                        && options
                            .device_id
                            .as_ref()
                            .is_none_or(|id| item["device_id"].as_str() == Some(id))
                })
                .collect::<Vec<_>>()
        }
        Err(error) => {
            report["usb_enumeration_error"] = error_record("usb_inventory", &error);
            Vec::new()
        }
    };
    report["usb_inventory_limit"] = 512.into();
    report["usb_inventory_truncated"] = usb_truncated.into();
    report["usb_devices"] = json!(&usb);
    let (all, enumeration_failures) = match enumerate_hid_diagnostics() {
        Ok(items) => items,
        Err(error) => {
            report["ok"] = false.into();
            report["analysis_status"] = "enumeration_failed".into();
            report["error"] = error_record("enumeration", &error);
            return report;
        }
    };
    report["enumeration_failures"] = enumeration_failures
        .into_iter()
        .filter(|item| {
            options.vid.is_none_or(|vid| item["vid"].as_u64() == Some(u64::from(vid)))
                && options.pid.is_none_or(|pid| item["pid"].as_u64() == Some(u64::from(pid)))
        })
        .collect::<Vec<_>>()
        .into();
    let mut selected = Vec::new();
    let mut summaries = Vec::new();
    for item in all.iter().filter(|item| {
        options.vid.is_none_or(|vid| item.vendor_id == vid) && options.pid.is_none_or(|pid| item.product_id == pid)
    }) {
        if summaries.len() >= 128 || Instant::now() >= deadline {
            report["enumeration_truncated"] = true.into();
            break;
        }
        let mut summary = interface_summary(item);
        match transport_evidence(&item.path) {
            Ok(evidence) => {
                summary["device_id"] = json!(evidence.device_id);
                summary["transport"] = evidence.transport.into();
                summary["ancestry_kinds"] = json!(evidence.ancestry_kinds);
            }
            Err(error) => {
                summary["transport"] = "unknown".into();
                summary["transport_error"] = error_record("transport", &error);
            }
        }
        if options
            .device_id
            .as_ref()
            .is_some_and(|id| summary["device_id"].as_str() != Some(id))
            || options
                .interface_id
                .as_ref()
                .is_some_and(|id| summary["interface_id"].as_str() != Some(id))
            || options.mi.is_some_and(|mi| item.interface_number != mi)
        {
            continue;
        }
        summaries.push(summary);
        selected.push(item.clone());
    }
    let mut guide_pairs = selected
        .iter()
        .map(|item| (item.vendor_id, item.product_id))
        .collect::<BTreeSet<_>>();
    guide_pairs.extend(
        usb.iter()
            .filter_map(|item| Some((u16::try_from(item["vid"].as_u64()?).ok()?, u16::try_from(item["pid"].as_u64()?).ok()?))),
    );
    let guides = guide_pairs
        .into_iter()
        .map(|(vid, pid)| brand_guide(vid, pid))
        .collect::<Vec<_>>();
    report["brand_guides"] = guides.into();
    if let (Some(vid), Some(pid)) = (options.vid, options.pid) {
        report["target"] = json!({"vid":vid,"pid":pid,"device_id":options.device_id,"interface_id":options.interface_id});
        report["brand_guide"] = brand_guide(vid, pid);
    }
    report["interfaces"] = summaries.clone().into();
    if options.vid.is_none() {
        report["summary"] = "仅枚举设备，未发送查询；按 VID/PID 运行 --analyze，多台相同型号时加 --device-id。".into();
        let mut devices = device_inventory(&summaries).as_array().cloned().unwrap_or_default();
        for item in &usb {
            if !devices.iter().any(|device| device["device_id"] == item["device_id"]) {
                devices.push(item.clone());
            }
        }
        report["devices"] = devices.into();
        return report;
    }
    if selected.is_empty() {
        report["analysis_status"] = if usb.is_empty() {
            "not_found"
        } else {
            "usb_without_selected_readable_hid"
        }
        .into();
        report["summary"] = "未取得所选可读 HID 接口；若 usb_devices 非空，USB 节点实际存在，可能是 XInput/音频/私有驱动或选择条件不符。请核对设备类、driver_service、enumeration_failures；不能断言独占。".into();
        return report;
    }
    let physical = summaries
        .iter()
        .filter_map(|item| item["device_id"].as_str())
        .collect::<BTreeSet<_>>();
    if physical.len() > 1 {
        report["analysis_status"] = "ambiguous_device".into();
        report["summary"] = "存在多台相同 VID/PID 的物理设备，必须用 --device-id 或 --interface-id 选择。".into();
        return report;
    }

    let mut findings = Vec::new();
    let mut attempts = Vec::new();
    let mut diagnosed = Vec::new();
    let mut sharing_conflict = false;
    let mut manual = None;
    let mut manual_path = None;
    if let Some(value) = &options.protocol {
        let candidate = if options.raw_only {
            crate::profiles::check_import(value).map(|()| {
                let mut p = normalize_profile(value, Some("analysis_probe"), Some(1));
                p.name = "原始查询".into();
                p.response.battery_offset = 0;
                p
            })
        } else {
            crate::profiles::import_protocol(&crate::profiles::custom_profile("analysis_probe", "协议试读", 1), value)
        };
        let profile = match candidate {
            Ok(p) => p,
            Err(error) => {
                report["analysis_status"] = "invalid_candidate".into();
                report["summary"] = error.into();
                return report;
            }
        };
        let mut errors = validate_profile(&profile);
        // A raw multi-collection diagnostic may receive on a different path.
        let target = if options.raw_only {
            let mut matches = selected.iter().filter(|i| scope_matches(&profile, i));
            matches.next().filter(|_| matches.next().is_none())
        } else {
            match crate::battery::select_interface(&profile, &selected) {
                Ok(item) => item,
                Err(e) => {
                    errors.push(e);
                    None
                }
            }
        };
        manual_path = target.map(|item| item.path.as_str());
        if let Some(warning) = crate::profiles::identity_warning(&profile) {
            report["identity_warning"] = warning.into();
        }
        let sends_private = crate::profiles::private_query(&profile);
        if sends_private && !options.evidence.as_ref().is_some_and(valid_evidence) {
            report["analysis_status"] = "source_evidence_required".into();
            report["summary"] =
                "私有查询必须提供 --evidence 来源.json，含 source/function/read_only_reason；工具不会靠猜测发送。".into();
            return report;
        }
        if options.raw_only && (profile.protocol != "hid_exchange" || profile.request.attempts != 1) {
            report["analysis_status"] = "invalid_candidate".into();
            report["summary"] = "--raw-only 只接受单轮 hid_exchange 传输，不使用电量偏移。".into();
            return report;
        }
        if (options.output_method.is_some() || !options.input_interface_ids.is_empty())
            && (!options.raw_only || profile.request.write != "output" || profile.request.read != "input")
        {
            report["analysis_status"] = "invalid_candidate".into();
            report["summary"] = "显式 Output/多集合诊断只接受 --raw-only 的单轮 Output→Input 查询。".into();
            return report;
        }
        if manual_path.is_none() || !errors.is_empty() {
            report["analysis_status"] = "invalid_candidate".into();
            report["summary"] = "候选必须通过校验且恰好匹配一个所选接口；不能越过目标设备。".into();
            report["errors"] = json!(errors);
            return report;
        }
        manual = Some(profile);
    }
    for (interface, mut summary) in selected.iter().zip(summaries).take(16) {
        if Instant::now() >= deadline {
            findings.push("诊断预算已用完，未执行部分阶段；已有证据保留，不应将跳过解释为失败。".to_owned());
            break;
        }
        if summary["transport"] != "usb" {
            summary["skipped"] = "无法证明是 USB 总线，或设备属于 Bluetooth；不在本次自动试读范围。".into();
            diagnosed.push(summary);
            continue;
        }
        let ids = match report_ids(&interface.path) {
            Ok(ids) => {
                summary["report_ids"] = json!(&ids);
                Some(ids)
            }
            Err(error) => {
                summary["descriptor_error"] = error_record("report_ids", &error);
                None
            }
        };
        let access = match evidence_lock(interface) {
            Ok(Some(_lock)) => access_probe(&interface.path),
            Ok(None) => {
                summary["contention"] = json!({"classification":"batterytray_internal_contention","owner":null,"note":"本程序读取锁等待超时，不代表厂商独占"});
                diagnosed.push(summary);
                continue;
            }
            Err(error) => {
                summary["lock_error"] = error_record("lock", &error);
                diagnosed.push(summary);
                continue;
            }
        };
        let share = access.as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item["win32_code"].as_u64().is_some_and(|code| [32, 33].contains(&code)))
        });
        sharing_conflict |= share;
        summary["access_probes"] = access;
        if share {
            summary["skipped"] = "Windows 返回共享冲突；仅记录错误和上下文，不继续私有查询，不猜占用者。".into();
            diagnosed.push(summary);
            continue;
        }
        let Some(ids) = ids else {
            diagnosed.push(summary);
            continue;
        };
        if options.feature_id.is_some_and(|id| !ids.feature.contains(&id)) {
            summary["requested_feature_skipped"] = "指定 Feature ID 不在本接口声明列表内，不做猜测扫描".into();
        }
        summary["passive"] = collect_passive(interface, &ids, deadline, options);
        sharing_conflict |= contains_code(&summary["passive"], &[32, 33]);
        if options.raw_only && manual_path == Some(interface.path.as_str()) {
            if let Some(profile) = manual.as_ref() {
                let payload = crate::protocol::parse_hex(&profile.request.bytes_hex).unwrap_or_default();
                let mut declared = match profile.request.write.as_str() {
                    "feature" => payload.first().is_some_and(|id| ids.feature.contains(id)),
                    "output" => payload.first().is_some_and(|id| ids.output.contains(id)),
                    _ => true,
                };
                if matches!(profile.request.read.as_str(), "feature" | "both") {
                    let (id, _) = crate::battery::feature_selector(profile);
                    declared &= ids.feature.contains(&id);
                }
                if interface.usage_page < 0xFF00 || !declared {
                    summary["raw_error"] = "原始私有传输只允许厂商集合和已声明的发送 Report ID".into();
                } else if !sharing_conflict && Instant::now() < deadline {
                    let (method, arm) = raw_output_settings(options, profile);
                    let mut attempt = if options.output_method.is_some() || !options.input_interface_ids.is_empty() {
                        let inputs = options
                            .input_interface_ids
                            .iter()
                            .map(|id| {
                                all.iter()
                                    .find(|item| interface_summary(item)["interface_id"].as_str() == Some(id.as_str()))
                                    .cloned()
                                    .ok_or_else(|| format!("未找到输入接口 {id}，请重新枚举"))
                            })
                            .collect::<std::result::Result<Vec<_>, _>>();
                        match inputs {
                            Ok(inputs) => crate::platform::hid::diagnostic_exchange(
                                interface,
                                &inputs,
                                profile,
                                method == "interrupt",
                                options.listen_ms,
                            ),
                            Err(error) => {
                                json!({"raw_only":true,"candidate_read":false,"raw_exchange_completed":false,"error":error})
                            }
                        }
                    } else {
                        raw_attempt(
                            DiagnosticHidBackend,
                            interface,
                            profile,
                            json!({"recipe":"agent_raw_query","evidence":options.evidence,"source_verified_by_tool":false}),
                        )
                    };
                    if profile.request.write == "output" {
                        attempt["output_method"] = method.into();
                        attempt["input_before_output"] = arm.into();
                    }
                    attempt["source"] =
                        json!({"recipe":"agent_raw_query","evidence":options.evidence,"source_verified_by_tool":false});
                    attempt["interface_id"] = summary["interface_id"].clone();
                    sharing_conflict |= contains_code(&attempt, &[32, 33]);
                    attempts.push(attempt);
                }
            }
            diagnosed.push(summary);
            continue;
        }
        sharing_conflict |= contains_code(&summary["passive"], &[32, 33]);
        if !sharing_conflict && !options.passive_only && Instant::now() < deadline {
            let mut candidates = Vec::new();
            if let Some(profile) = manual.as_ref().filter(|_| manual_path == Some(interface.path.as_str())) {
                candidates.push((
                    profile.clone(),
                    json!({"recipe":"agent_supplied","evidence":options.evidence,"source_verified_by_tool":false}),
                ));
            } else if manual.is_none() {
                match standard_battery_fields(&interface.path) {
                    Ok(fields) => {
                        summary["standard_fields"] = fields.iter().map(|field| field.describe()).collect::<Vec<_>>().into();
                        candidates.extend(fields.iter().filter_map(|field|profile_from_standard_battery(interface,field,"analysis_probe","Standard HID battery",1))
                            .take(2).map(|profile|(profile,json!({"recipe":"standard_battery_strength","source":"Windows HID parser; Usage 0x06:0x20"}))));
                    }
                    Err(error) => summary["standard_fields_error"] = error_record("standard_battery_fields", &error),
                }
                candidates.extend(automatic_profiles(interface, &ids));
            }
            for (profile, source) in candidates {
                if Instant::now() >= deadline {
                    break;
                }
                let mut attempt = candidate_attempt(DiagnosticHidBackend, interface, profile, source);
                attempt["interface_id"] = summary["interface_id"].clone();
                let success = attempt["candidate_read"] == true;
                attempts.push(attempt);
                if success {
                    break;
                }
            }
        }
        diagnosed.push(summary);
    }
    let success = attempts.iter().any(|attempt| attempt["candidate_read"] == true);
    let decoded = attempts.iter().any(|attempt| attempt["decoded_read"] == true);
    sharing_conflict |= attempts
        .iter()
        .any(|attempt| contains_code(&attempt["wire_trace"], &[32, 33]));
    let internal_contention = diagnosed.iter().any(|item| item.get("contention").is_some())
        || attempts.iter().any(|attempt| {
            attempt["wire_trace"].as_array().is_some_and(|events| {
                events
                    .iter()
                    .any(|event| event["classification"] == "batterytray_internal_contention")
            })
        });
    if internal_contention {
        findings.push("本程序内部锁存在竞争；先核对托盘/诊断是否并发，不归因于厂商软件。".to_owned());
    }
    if sharing_conflict {
        findings.push("已观测 Win32 32/33 共享冲突；具体句柄所有者未知，不能把相关进程名单当成占用证据。".to_owned());
    }
    findings.push("Win32 5 仅表示拒绝访问：可能是集合权限、系统保护或访问方式；超时/无报告也不能证明独占或休眠。".to_owned());
    findings.push("没有停止进程、改驱动、提权、联网或写设备配置；失败时把 JSON 与 Markdown 一并交给维护者。".to_owned());
    if decoded && !success {
        findings.push("已解码到数值，但无法排除接收器旧状态；见 freshness_check 和查询前 baseline。两次相同电量不是新鲜度证明，也不是旧数据的确定证据。不要据此宣称接入验证成功。".to_owned());
    } else if !success {
        findings.push(
            "常用路径未得到有效电量解码。按品牌路线追踪目标型号，再用 --analyze --protocol 候选.json 通过同一 EXE 验证。"
                .to_owned(),
        );
    }
    if selected.len() > 16 {
        findings.push(format!("共 {} 个接口，仅诊断前16个；用 --interface-id 继续检查跳过接口。", selected.len()));
    }
    report["interfaces"] = json!(&diagnosed);
    report["attempts"] = attempts.into();
    report["findings"] = findings.into();
    report["analysis_status"] = if success {
        "candidate_read"
    } else if sharing_conflict {
        "sharing_conflict"
    } else if internal_contention {
        "batterytray_internal_contention"
    } else if decoded {
        "decoded_unverified"
    } else if diagnosed.iter().all(|item| item["transport"] != "usb") {
        "unsupported_or_unknown_transport"
    } else if options.passive_only || options.raw_only {
        "evidence_collected"
    } else {
        "needs_protocol_or_access_review"
    }
    .into();
    report["summary"] = if success {
        "已通过设备新鲜度检查，仍须用户确认实际电量；未自动添加。"
    } else if decoded {
        "已解码到电量数值，新鲜度尚未确认，不能算当前电量读取成功；已保留查询与对照证据。"
    } else {
        "未确认可用电量；已保存分阶段证据与品牌路线，不能据此断言被独占。"
    }
    .into();
    report["elapsed_ms"] = (started.elapsed().as_millis() as u64).into();
    report["budget_exhausted"] = (Instant::now() >= deadline).into();
    report
}

fn device_inventory(interfaces: &[Value]) -> Value {
    let mut devices = BTreeMap::<String, Value>::new();
    for interface in interfaces {
        let key = format!("{}:{}:{}", interface["vid"], interface["pid"], interface["device_id"]);
        let entry=devices.entry(key).or_insert_with(||json!({"vid":interface["vid"],"pid":interface["pid"],"brand":interface["brand"],"product":interface["product"],"device_id":interface["device_id"],"transport":interface["transport"],"interface_ids":[]}));
        if let Some(ids) = entry["interface_ids"].as_array_mut() {
            ids.push(interface["interface_id"].clone());
        }
    }
    devices.into_values().collect::<Vec<_>>().into()
}

/// Save both report forms before emitting stdout (GUI-subsystem EXEs may have
/// no attached console). One file pair is sufficient to share with a maintainer.
pub fn save_report(mut report: Value, output: Option<&Path>) -> Result<Value> {
    let path = output.map(Path::to_path_buf).unwrap_or_else(|| {
        ConfigStore::from_env().directory().join("diagnostics").join(format!(
            "analysis-{}-{}.json",
            chrono::Local::now().format("%Y%m%d-%H%M%S-%3f"),
            std::process::id()
        ))
    });
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()?.join(path)
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let markdown_path = PathBuf::from(format!("{}.md", path.display()));
    report["report_path"] = path.display().to_string().into();
    report["markdown_path"] = markdown_path.display().to_string().into();
    if path.extension().and_then(|value| value.to_str()) != Some("json") {
        return Err(BatteryTrayError::Invalid("--out 必须是新的 .json 报告文件".to_owned()));
    }
    use std::io::Write;
    // create_new prevents reports from overwriting candidates, config or an EXE.
    let mut json_file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    let mut markdown_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&markdown_path)?;
    json_file.write_all(&serde_json::to_vec_pretty(&report)?)?;
    markdown_file.write_all(markdown(&report).as_bytes())?;
    Ok(report)
}

fn related_processes() -> Value {
    match process_names() {
        Ok(items) => {
            json!({"candidates_only_not_handle_owners":items,"owner_identification":"not_performed","note":"只列相关可执行文件名/PID，不读取命令行、路径或结束进程。"})
        }
        Err(error) => error_record("process_inventory", &error),
    }
}

fn contains_code(value: &Value, codes: &[u32]) -> bool {
    match value {
        Value::Object(map) => {
            map.get("win32_code")
                .and_then(Value::as_u64)
                .is_some_and(|code| codes.iter().any(|wanted| u64::from(*wanted) == code))
                || map.values().any(|value| contains_code(value, codes))
        }
        Value::Array(items) => items.iter().any(|value| contains_code(value, codes)),
        _ => false,
    }
}

fn valid_evidence(value: &Value) -> bool {
    ["source", "function", "read_only_reason"].iter().all(|key| {
        value[*key]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty() && text.len() <= 2048)
    })
}

fn execution_context() -> Value {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = HANDLE::default();
    // SAFETY: read-only query of this process token; no privileges are changed.
    if let Err(error) = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } {
        return json!({"elevated":null,"error":error.to_string()});
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    // SAFETY: output points to a correctly sized POD; token stays live for the call.
    let result = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    };
    // SAFETY: this function owns token and closes it once.
    let _closed = unsafe { CloseHandle(token) };
    match result {
        Ok(()) => json!({"elevated":elevation.TokenIsElevated!=0,"privileges_changed":false}),
        Err(error) => json!({"elevated":null,"error":error.to_string()}),
    }
}

fn process_names() -> Result<Vec<Value>> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    // SAFETY: read-only process snapshot, no process handle with control rights.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }?;
    let result = {
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut items = Vec::new();
        // SAFETY: entry is correctly sized, writable, and snapshot is live.
        let mut next = unsafe { Process32FirstW(snapshot, &mut entry) };
        while next.is_ok() {
            let end = entry
                .szExeFile
                .iter()
                .position(|value| *value == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            let lower = name.to_lowercase();
            if [
                "razer",
                "synapse",
                "logi",
                "lghub",
                "asus",
                "armoury",
                "rog",
                "ghelper",
                "lightingservice",
                "rz",
                "battletray",
                "battery-tray",
            ]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
            {
                items.push(
                    json!({"pid":entry.th32ProcessID,"name":name,"current_analyzer":entry.th32ProcessID==std::process::id()}),
                );
            }
            // SAFETY: same live snapshot and initialized process entry.
            next = unsafe { Process32NextW(snapshot, &mut entry) };
        }
        Ok(items)
    };
    // SAFETY: this function owns snapshot and closes it once.
    let _closed = unsafe { CloseHandle(snapshot) };
    result
}

#[cfg(test)]
mod omni_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Lock;
    impl HidLock for Lock {}
    struct Device {
        reads: Arc<AtomicUsize>,
        writes: Arc<AtomicUsize>,
        answer: bool,
        requires_query: bool,
    }
    impl HidDevice for Device {
        fn set_feature(&mut self, _: &[u8]) -> Result<bool> {
            self.writes.fetch_add(1, Ordering::Relaxed);
            Ok(true)
        }
        fn write_output(&mut self, _: &[u8]) -> Result<bool> {
            self.writes.fetch_add(1, Ordering::Relaxed);
            Ok(true)
        }
        fn get_feature(&mut self, _: Option<usize>, _: u8) -> Result<Option<Vec<u8>>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            Ok((self.answer && (!self.requires_query || self.writes.load(Ordering::Relaxed) > 0)).then_some(vec![3, 0, 73, 0]))
        }
        fn read_input(&mut self, _: u32) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
        fn last_error(&self) -> u32 {
            if self.answer {
                0
            } else {
                5
            }
        }
    }
    struct Backend {
        reads: Arc<AtomicUsize>,
        writes: Arc<AtomicUsize>,
        code: Option<u32>,
        answer: bool,
        requires_query: bool,
    }
    impl HidBackend for Backend {
        fn enumerate(&mut self) -> Result<Vec<HidInterface>> {
            Ok(Vec::new())
        }
        fn open(&mut self, _: &HidInterface, _: OpenOptions) -> Result<Box<dyn HidDevice>> {
            if let Some(code) = self.code {
                return Err(BatteryTrayError::HidOperation {
                    operation: "CreateFileW".to_owned(),
                    code,
                    message: "fixture".to_owned(),
                });
            }
            Ok(Box::new(Device {
                reads: Arc::clone(&self.reads),
                writes: Arc::clone(&self.writes),
                answer: self.answer,
                requires_query: self.requires_query,
            }))
        }
        fn lock(&mut self, _: &str, _: u32) -> Result<Option<Box<dyn HidLock>>> {
            Ok(Some(Box::new(Lock)))
        }
        fn duplicate(&self) -> Self {
            Self {
                reads: Arc::clone(&self.reads),
                writes: Arc::clone(&self.writes),
                code: self.code,
                answer: self.answer,
                requires_query: self.requires_query,
            }
        }
    }
    fn fixture() -> (HidInterface, DeviceProfile, Backend) {
        let interface = HidInterface {
            path: "fixture interface".to_owned(),
            vendor_id: 0x1532,
            product_id: 190,
            product: "fixture".to_owned(),
            manufacturer: String::new(),
            serial: String::new(),
            usage_page: 0xFF00,
            usage: 1,
            input_len: 0,
            output_len: 0,
            feature_len: 4,
            interface_number: 2,
        };
        let mut profile = crate::diagnostics::seed(&interface);
        profile.protocol = "hid_exchange".to_owned();
        profile.request.write = "none".to_owned();
        profile.request.read = "feature".to_owned();
        profile.response.report_id = 3;
        profile.response.battery_offset = 2;
        let backend = Backend { reads: Arc::default(), writes: Arc::default(), code: None, answer: true, requires_query: false };
        (interface, profile, backend)
    }
    #[test]
    fn wizard_records_a_single_real_attempt_without_identifiers_or_extra_reads() {
        let (mut interface, mut profile, backend) = fixture();
        interface.serial = "PRIVATE_SERIAL".into();
        interface.path = "PRIVATE_DEVICE_PATH".into();
        profile.request.write = "feature".into();
        profile.request.bytes_hex = "03 07".into();
        profile.request.settle_ms = 0;
        profile.response.report_id = 4;
        let reads = backend.reads.clone();
        let writes = backend.writes.clone();
        let scoped = ScopedBackend { inner: backend, interface, profile: profile.clone(), trace: Trace::default() };
        let (r, evidence) = wizard_read(scoped, &profile);
        assert_eq!(r.detail["failure_reason"], "identity_mismatch");
        assert_eq!(evidence["wire"][0]["hex"], "03 07 00 00");
        assert_eq!(evidence["wire"][1]["hex"], "03 00 49 00");
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        assert_eq!(writes.load(Ordering::Relaxed), 1);
        assert!(!evidence.to_string().contains("PRIVATE"));
    }

    #[test]
    fn repeated_cached_receiver_values_are_evidence_not_verified_success() {
        let (interface, profile, backend) = fixture();
        let writes = Arc::clone(&backend.writes);
        let reads = Arc::clone(&backend.reads);
        let result = candidate_attempt(backend, &interface, profile, json!({"recipe":"fixture"}));
        assert_eq!(result["candidate_read"], false);
        assert_eq!(result["decoded_read"], true);
        assert_eq!(result["freshness_check"]["repeatable_decode"], true);
        assert_eq!(result["freshness_check"]["identical_responses"], true);
        assert_eq!(result["freshness_check"]["device_cache_excluded"], false);
        assert!(result["freshness_check"]["risk_factors"]
            .as_array()
            .is_some_and(|risks| risks.iter().any(|risk| risk == "no_explicit_query_observed")));
        assert_eq!(result["readings"][1]["percent"], 73);
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        assert_eq!(reads.load(Ordering::Relaxed), 2);
        assert!(result["wire_trace"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["hex"] == "03 00 49 00")));
    }
    #[test]
    fn active_query_runs_in_both_rounds_and_baseline_does_not_prove_freshness() {
        for requires_query in [false, true] {
            let (interface, mut profile, mut backend) = fixture();
            backend.requires_query = requires_query;
            profile.request.write = "feature".to_owned();
            profile.request.bytes_hex = "03 F7".to_owned();
            let writes = Arc::clone(&backend.writes);
            let result = candidate_attempt(backend, &interface, profile, json!({"recipe":"synthetic_fixture"}));
            assert_eq!(result["decoded_read"], true);
            assert_eq!(writes.load(Ordering::Relaxed), 2);
            assert_eq!(result["freshness_check"]["successful_query_writes"], 2);
            assert_eq!(result["freshness_check"]["query_dependency_observed"], requires_query);
            assert_eq!(result["baseline"]["percent"], if requires_query { Value::Null } else { json!(73) });
            assert_eq!(result["candidate_read"], false);
            assert_eq!(result["freshness_check"]["freshness_verified"], false);
        }
    }
    #[test]
    fn changed_numbers_and_offline_or_cached_readings_do_not_bypass_freshness_gate() {
        let (_, profile, _) = fixture();
        let mut a = Reading::new(&profile, Some(73), ReadingStatus::Ok, "");
        let mut b = Reading::new(&profile, Some(74), ReadingStatus::Ok, "");
        a.detail.insert("raw".into(), json!("03 00 49 00"));
        b.detail.insert("raw".into(), json!("03 00 4A 00"));
        let check = freshness_check(&[a.clone(), b], &[], None);
        assert_eq!(check["repeatable_decode"], true);
        assert_eq!(check["identical_responses"], false);
        assert_eq!(check["freshness_verified"], false);
        for status in [ReadingStatus::Offline, ReadingStatus::Sleeping, ReadingStatus::Error] {
            a.status = status;
            assert!(!decoded_reading(&a));
        }
        a.status = ReadingStatus::Ok;
        a.detail.insert("cached".into(), true.into());
        assert!(!decoded_reading(&a));
        a.detail.remove("cached");
        a.detail.insert("matched".into(), false.into());
        assert!(!decoded_reading(&a));
    }
    #[test]
    fn access_denied_and_sharing_errors_keep_distinct_native_evidence() {
        for code in [5, 32] {
            let (interface, profile, mut backend) = fixture();
            backend.code = Some(code);
            let result = candidate_attempt(backend, &interface, profile, json!({"recipe":"fixture"}));
            assert_eq!(result["candidate_read"], false);
            assert_eq!(result["readings"][0]["detail"]["win32_code"], code);
            let trace = result["wire_trace"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["stage"] == "open"))
                .unwrap_or(&Value::Null);
            assert_eq!(trace["win32_code"], code);
            assert_eq!(trace["classification"], classify_code(Some(code)));
        }
    }
    #[test]
    fn silent_read_with_access_error_is_not_an_exclusive_owner_claim() {
        let (interface, profile, mut backend) = fixture();
        backend.answer = false;
        let result = candidate_attempt(backend, &interface, profile, json!({"recipe":"fixture"}));
        assert_eq!(result["candidate_read"], false);
        assert_eq!(result["readings"][0]["detail"]["win32_code"], 5);
        assert_eq!(result["readings"][0]["status"], "error");
        assert_eq!(result["readings"][0]["detail"]["failure_reason"], "transport_error");
        assert_eq!(result["readings"][0]["detail"]["read_report_id_source"], "response.report_id");
        assert_eq!(result["readings"][0]["detail"]["feature_len"], 4);
        assert!(contains_code(&result["wire_trace"], &[5]));
    }
    #[test]
    fn scoped_backend_rejects_an_unselected_interface() {
        let (interface, profile, backend) = fixture();
        let mut other = interface.clone();
        other.path = "other physical unit".to_owned();
        let mut scoped = ScopedBackend { inner: backend, interface, profile, trace: Trace::default() };
        assert!(scoped.open(&other, OpenOptions::default()).is_err());
    }
    #[test]
    fn report_pair_is_saved_and_existing_files_are_never_overwritten() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = crate::test_support::temp_dir()?;
        let path = dir.path().join("report.json");
        let report = json!({"ok":true,"analysis_status":"fixture","tool_version":"fixture","summary":"fixture","findings":[]});
        let saved = save_report(report.clone(), Some(&path))?;
        assert!(Path::new(saved["markdown_path"].as_str().unwrap_or("")).is_file());
        let before = std::fs::read(&path)?;
        assert!(save_report(report, Some(&path)).is_err());
        assert_eq!(std::fs::read(path)?, before);
        Ok(())
    }
    #[test]
    fn private_query_provenance_requires_each_meaningful_field() {
        assert!(!valid_evidence(&json!({"source":"official"})));
        assert!(valid_evidence(&json!({"source":"official","function":"getBattery","read_only_reason":"battery query only"})));
    }

    #[test]
    fn raw_exchange_never_promotes_a_byte_to_battery_or_exports_protocol() {
        let (interface, mut profile, backend) = fixture();
        profile.response.battery_offset = -1;
        let writes = Arc::clone(&backend.writes);
        let report = raw_attempt(backend, &interface, &profile, json!({"recipe":"fixture raw"}));
        assert_eq!(report["raw_only"], true);
        assert_eq!(report["candidate_read"], false);
        assert!(report.get("protocol").is_none());
        assert!(report.get("percent").is_none());
        assert!(report["wire_trace"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["hex"] == "03 00 49 00")));
        assert_eq!(writes.load(Ordering::Relaxed), 0);
    }
}
