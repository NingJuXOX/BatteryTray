//! Explicit diagnostic Output route with inputs armed before the command.
use super::*;
use crate::diagnostics::classify_code;
use crate::profiles::DeviceProfile;
use crate::protocol::{hex_dump, response_matches};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

trait Channel {
    fn id(&self) -> &str;
    fn arm(&mut self) -> Result<Option<Vec<u8>>>;
    fn poll(&mut self) -> Result<Option<Vec<u8>>>;
    fn send(&mut self, bytes: &[u8], interrupt: bool) -> Result<bool>;
    fn code(&self) -> u32;
}

struct NativeChannel {
    id: String,
    device: WindowsHidDevice,
}

impl Channel for NativeChannel {
    fn id(&self) -> &str {
        &self.id
    }
    fn code(&self) -> u32 {
        self.device.last_error
    }
    fn arm(&mut self) -> Result<Option<Vec<u8>>> {
        let d = &mut self.device;
        if d.pending.is_some() {
            return Err(BatteryTrayError::Invalid("输入已经挂起".into()));
        }
        let mut pending = PendingRead::new(d.event, usize::from(d.interface.input_len));
        let mut count = 0;
        // SAFETY: the event and read handle belong to d. The heap buffers are
        // retained in d.pending until completion; d's Drop cancels and drains.
        let result = unsafe {
            ResetEvent(d.event).and_then(|_| {
                ReadFile(d.read_handle, Some(&mut pending.buffer), Some(&mut count), Some(&mut *pending.overlapped))
            })
        };
        if result.is_ok() {
            pending.buffer.truncate(count as usize);
            return Ok(Some(pending.buffer));
        }
        // SAFETY: capture the error immediately after the native operation.
        let code = unsafe { GetLastError() };
        if code == ERROR_IO_PENDING {
            d.pending = Some(pending);
            return Ok(None);
        }
        d.last_error = code.0;
        Err(hid_error("prearm ReadFile"))
    }
    fn poll(&mut self) -> Result<Option<Vec<u8>>> {
        let d = &mut self.device;
        let Some(pending) = d.pending.take() else {
            return Ok(None);
        };
        // SAFETY: the event belongs to the outstanding read; no wait here.
        let status = unsafe { WaitForSingleObject(d.event, 0) };
        if status != WAIT_OBJECT_0 {
            d.pending = Some(pending);
            if status.0 != 258 {
                d.remember_error();
                return Err(hid_error("input WaitForSingleObject"));
            }
            return Ok(None);
        }
        let mut count = 0;
        // SAFETY: the event signalled; pending and count outlive this call.
        if unsafe { GetOverlappedResult(d.read_handle, &*pending.overlapped, &mut count, false) }.is_err() {
            d.remember_error();
            return Err(hid_error("input GetOverlappedResult"));
        }
        let mut bytes = pending.buffer;
        bytes.truncate(count as usize);
        Ok(Some(bytes))
    }
    fn send(&mut self, bytes: &[u8], interrupt: bool) -> Result<bool> {
        if !interrupt {
            return self.device.write_output(bytes);
        }
        self.device.last_error = 0;
        let mut prepared =
            output_report_buffer(bytes, self.device.interface.output_len).inspect_err(|_| self.device.last_error = 87)?;
        Ok(self.device.transfer(TransferKind::Interrupt, 0, &mut prepared).is_some())
    }
}

fn record_input(trace: &mut Vec<Value>, id: &str, bytes: &[u8], phase: &str, profile: &DeviceProfile) -> bool {
    let matched = phase == "after_send" && response_matches(profile, bytes);
    trace.push(json!({"operation":"input","interface_id":id,"phase":phase,"ok":true,"matched":matched,
        "length":bytes.len(),"hex":hex_dump(&bytes[..bytes.len().min(4096)]),"raw_truncated":bytes.len()>4096}));
    matched
}

fn run<C: Channel>(
    channels: &mut [C],
    payload: &[u8],
    profile: &DeviceProfile,
    interrupt: bool,
    listen_ms: u32,
    trace: &mut Vec<Value>,
) -> Result<bool> {
    // Drain a bounded number of queued packets, then leave every read pending.
    // A saturated queue prevents sending, rather than claiming a prearmed read.
    for channel in channels.iter_mut() {
        let mut armed = false;
        for _ in 0..8 {
            let armed_result = channel.arm();
            if let Err(error) = &armed_result {
                trace.push(json!({"operation":"arm_input","interface_id":channel.id(),"ok":false,"win32_code":error.win32_code(),"error":error.to_string()}));
            }
            match armed_result? {
                Some(bytes) => {
                    record_input(trace, channel.id(), &bytes, "before_send", profile);
                }
                None => {
                    armed = true;
                    break;
                }
            }
        }
        if !armed {
            return Err(BatteryTrayError::Hid("发送前输入队列持续有包；本轮未发送".into()));
        }
        trace.push(json!({"operation":"arm_input","interface_id":channel.id(),"ok":true}));
    }
    let Some(control) = channels.first_mut() else {
        return Err(BatteryTrayError::Invalid("缺少控制接口".into()));
    };
    let started = Instant::now();
    let result = control.send(payload, interrupt);
    trace.push(json!({"operation":"output","interface_id":control.id(),"ok":matches!(&result,Ok(true)),
        "api":if interrupt {"overlapped WriteFile"} else {"IOCTL_HID_SET_OUTPUT_REPORT"},
        "length":payload.len(),"hex":hex_dump(&payload[..payload.len().min(4096)]),"raw_truncated":payload.len()>4096,"elapsed_ms":started.elapsed().as_millis() as u64,
        "win32_code":control.code(),"classification":classify_code(Some(control.code())),"error":result.as_ref().err().map(ToString::to_string)}));
    if !result? {
        return Err(BatteryTrayError::Hid("Output 发送失败；不自动切换路径或重发".into()));
    }
    let deadline = Instant::now() + Duration::from_millis(u64::from(listen_ms.clamp(50, 5000)));
    let mut matched = false;
    while Instant::now() < deadline && trace.len() < 80 {
        for channel in channels.iter_mut() {
            let polled = channel.poll();
            if let Err(error) = &polled {
                trace.push(json!({"operation":"input","interface_id":channel.id(),"ok":false,"win32_code":error.win32_code(),"error":error.to_string()}));
            }
            if let Some(bytes) = polled? {
                matched |= record_input(trace, channel.id(), &bytes, "after_send", profile);
                // Immediate rearm completions are also captured, never dropped.
                let mut pending = false;
                for _ in 0..8 {
                    match channel.arm()? {
                        Some(bytes) => {
                            matched |= record_input(trace, channel.id(), &bytes, "after_send", profile);
                        }
                        None => {
                            pending = true;
                            break;
                        }
                    }
                }
                if !pending {
                    return Err(BatteryTrayError::Hid("输入队列持续有包，已停止并保留截取证据".into()));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    trace.push(json!({"operation":"input_window","listen_ms":listen_ms.clamp(50,5000),"matched_response_seen":matched,"capture_limit_reached":trace.len()>=80}));
    Ok(matched)
}

/// Native callers must pass only explicitly selected vendor inputs belonging to
/// the same physical USB parent. This function repeats those checks before I/O.
pub fn diagnostic_exchange(
    control: &HidInterface,
    inputs: &[HidInterface],
    profile: &DeviceProfile,
    interrupt: bool,
    listen_ms: u32,
) -> Value {
    let mut trace = Vec::new();
    let outcome = (|| -> Result<bool> {
        if inputs.len() > 3 || control.usage_page < 0xFF00 || control.input_len == 0 || control.output_len == 0 {
            return Err(BatteryTrayError::Invalid("控制集合须有厂商 Input/Output，额外输入集合最多3个".into()));
        }
        let parent = transport_evidence(&control.path)?;
        if parent.transport != "usb" || parent.device_id.is_none() {
            return Err(BatteryTrayError::Invalid("无法证明物理 USB 父设备".into()));
        }
        let mut interfaces = vec![control.clone()];
        for input in inputs {
            let evidence = transport_evidence(&input.path)?;
            if input.usage_page < 0xFF00
                || input.input_len == 0
                || input.vendor_id != control.vendor_id
                || input.product_id != control.product_id
                || evidence.transport != "usb"
                || evidence.device_id != parent.device_id
            {
                return Err(BatteryTrayError::Invalid("额外 Input 必须属于同一物理 USB 设备的厂商集合".into()));
            }
            if interfaces.iter().any(|item| item.path == input.path) {
                return Err(BatteryTrayError::Invalid("输入接口重复".into()));
            }
            interfaces.push(input.clone());
        }
        let mut keys = interfaces.iter().map(crate::battery::interface_lock_key).collect::<Vec<_>>();
        keys.sort();
        let mut backend = DiagnosticHidBackend;
        let mut locks = Vec::new();
        for key in keys {
            let result = backend.lock(&key, 1000);
            trace.push(json!({"operation":"lock","interface_id":key.trim_start_matches("if-"),"ok":matches!(&result,Ok(Some(_))),
                "classification":if matches!(&result,Ok(None)) {"batterytray_internal_contention"} else {"internal_lock"},
                "win32_code":result.as_ref().err().and_then(BatteryTrayError::win32_code),"error":result.as_ref().err().map(ToString::to_string)}));
            let lock = result?.ok_or_else(|| BatteryTrayError::Hid("batterytray_internal_contention".into()))?;
            locks.push(lock);
        }
        let mut channels = Vec::new();
        for (i, interface) in interfaces.iter().enumerate() {
            let id = crate::battery::interface_lock_key(interface)
                .trim_start_matches("if-")
                .to_owned();
            let ids = report_ids(&interface.path)?;
            let opened = WindowsHidDevice::open(interface, OpenOptions { write: i == 0, read: true });
            trace.push(json!({"operation":"open","interface_id":id,"ok":opened.is_ok(),"write":i==0,"read":true,"mi":interface.interface_number,
                "usage_page":interface.usage_page,"usage":interface.usage,"input_len":interface.input_len,"output_len":interface.output_len,"input_report_ids":ids.input,
                "win32_code":opened.as_ref().err().and_then(BatteryTrayError::win32_code),"error":opened.as_ref().err().map(ToString::to_string)}));
            let mut device = opened?;
            device.bounded_only = true;
            if i == 0 && !device.can_transfer() {
                return Err(BatteryTrayError::Hid("无法建立有超时的 Output 句柄".into()));
            }
            channels.push(NativeChannel { id, device });
        }
        let bytes = crate::protocol::parse_hex(&profile.request.bytes_hex)?;
        let prepared = output_report_buffer(&bytes, control.output_len)?;
        trace.push(json!({"operation":"prepare_output","provided_length":bytes.len(),"buffer_length":prepared.len(),
            "prepared_buffer_hex":hex_dump(&prepared[..prepared.len().min(4096)]),"raw_truncated":prepared.len()>4096}));
        run(&mut channels, &prepared, profile, interrupt, listen_ms, &mut trace)
        // Channels drop before locks: pending reads are cancelled and drained.
    })();
    json!({"raw_only":true,"candidate_read":false,"raw_exchange_completed":outcome.is_ok(),
        "matched_response_seen":outcome.as_ref().copied().unwrap_or(false),"error":outcome.err().map(|e|e.to_string()),
        "trace_truncated":trace.len()>=80,"wire_trace":trace,"interpretation":"只采集厂商原始包；before_send 数据不可当本次响应。未解码电量、未导入配置；没有匹配包仍不能证明独占或休眠。"})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    struct Fake {
        id: &'static str,
        log: Arc<Mutex<Vec<String>>>,
        packets: VecDeque<Vec<u8>>,
        fail_arm: bool,
        fail_send: bool,
    }
    impl Channel for Fake {
        fn id(&self) -> &str {
            self.id
        }
        fn code(&self) -> u32 {
            if self.fail_send {
                31
            } else {
                0
            }
        }
        fn arm(&mut self) -> Result<Option<Vec<u8>>> {
            if let Ok(mut log) = self.log.lock() {
                log.push(format!("arm:{}", self.id));
            }
            if self.fail_arm {
                return Err(BatteryTrayError::Hid("arm failed".into()));
            }
            Ok(None)
        }
        fn poll(&mut self) -> Result<Option<Vec<u8>>> {
            Ok(self.packets.pop_front())
        }
        fn send(&mut self, _: &[u8], interrupt: bool) -> Result<bool> {
            if let Ok(mut log) = self.log.lock() {
                log.push(format!("send:{interrupt}"));
            }
            Ok(!self.fail_send)
        }
    }
    fn fixture() -> (Vec<Fake>, DeviceProfile) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let channels = ["control", "event"]
            .map(|id| Fake { id, log: Arc::clone(&log), packets: VecDeque::new(), fail_arm: false, fail_send: false })
            .into();
        let profile = crate::profiles::normalize_profile(
            &json!({"protocol":"hid_exchange","response":{"report_id":1,"match_bytes":[{"offset":1,"mask":255,"value":160}]}}),
            Some("test"),
            Some(1),
        );
        (channels, profile)
    }
    #[test]
    fn all_inputs_are_armed_before_single_selected_write_and_cross_input_is_preserved() -> Result<()> {
        let (mut channels, profile) = fixture();
        channels[1].packets.push_back(vec![1, 160, 0, 0]);
        let mut trace = Vec::new();
        assert!(run(&mut channels, &[1, 160, 0, 0], &profile, true, 50, &mut trace)?);
        let log = channels[0].log.lock().map_err(|e| BatteryTrayError::Hid(e.to_string()))?;
        assert_eq!(&log[..3], &["arm:control", "arm:event", "send:true"]);
        assert_eq!(log.iter().filter(|s| s.starts_with("send:")).count(), 1);
        assert!(trace
            .iter()
            .any(|e| e["operation"] == "input" && e["interface_id"] == "event" && e["matched"] == true));
        Ok(())
    }
    #[test]
    fn failed_arm_prevents_sending_and_failed_write_never_changes_route() {
        let (mut channels, profile) = fixture();
        channels[1].fail_arm = true;
        assert!(run(&mut channels, &[1, 160], &profile, true, 50, &mut Vec::new()).is_err());
        assert!(!channels[0]
            .log
            .lock()
            .map(|l| l.iter().any(|s| s.starts_with("send:")))
            .unwrap_or(true));
        let (mut channels, profile) = fixture();
        channels[0].fail_send = true;
        assert!(run(&mut channels, &[1, 160], &profile, true, 50, &mut Vec::new()).is_err());
        assert_eq!(
            channels[0]
                .log
                .lock()
                .map(|l| l.iter().filter(|s| s.starts_with("send:")).count())
                .unwrap_or(0),
            1
        );
    }
    #[test]
    fn before_send_or_wrong_report_id_is_never_a_matching_response() {
        let (_, profile) = fixture();
        let mut trace = Vec::new();
        assert!(!record_input(&mut trace, "event", &[1, 160, 0], "before_send", &profile));
        assert!(!record_input(&mut trace, "event", &[3, 160, 0], "after_send", &profile));
        assert!(!record_input(&mut trace, "event", &[1, 161, 0], "after_send", &profile));
    }
    #[test]
    fn interrupt_uses_native_overlapped_writefile() -> Result<()> {
        // NUL is a local Windows sink, so this checks the real API selection
        // without transmitting anything to a peripheral.
        let handle = open_raw("NUL", GENERIC_WRITE.0, FILE_FLAG_OVERLAPPED)?;
        let mut device = WindowsHidDevice {
            interface: HidInterface {
                path: String::new(),
                vendor_id: 1,
                product_id: 1,
                product: String::new(),
                manufacturer: String::new(),
                serial: String::new(),
                usage_page: 0xFF00,
                usage: 1,
                input_len: 0,
                output_len: 64,
                feature_len: 0,
                interface_number: 0,
            },
            write_handle: HANDLE::default(),
            transfer_handle: handle,
            transfer_event: HANDLE::default(),
            read_handle: HANDLE::default(),
            event: HANDLE::default(),
            last_error: 0,
            bounded_only: true,
            pending: None,
            pending_transfer: None,
        };
        // SAFETY: private unnamed event, owned and closed by device.
        device.transfer_event =
            unsafe { CreateEventW(None, true, false, None) }.map_err(|e| BatteryTrayError::Hid(e.to_string()))?;
        assert_eq!(device.transfer(TransferKind::Interrupt, 0, &mut [0; 64]), Some(64));
        Ok(())
    }
}
