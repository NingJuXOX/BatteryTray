//! Windows HID backend: interface enumeration/inspection, raw Feature/Output/
//! Input transfers, and read-only descriptor probing for standard Battery
//! Strength fields.
//!
//! Implements `battery::HidBackend` / `HidDevice` with overlapped I/O and
//! timeouts; `standard_battery_fields` feeds the add-device candidates.
//! Cross-process locking is provided by `platform::sync`.
use crate::battery::{HidBackend, HidDevice, HidInterface, HidLock, OpenOptions};
use crate::descriptor::{ReportKind, StandardBatteryField};
use crate::error::{BatteryTrayError, Result};
use crate::platform::sync::{hid_lock_name, NamedMutex};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid, HidD_GetManufacturerString,
    HidD_GetPreparsedData, HidD_GetProductString, HidD_GetSerialNumberString, HidD_SetFeature, HidP_Feature, HidP_GetCaps,
    HidP_GetUsageValue, HidP_GetValueCaps, HidP_Input, HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_REPORT_TYPE, HIDP_VALUE_CAPS,
    PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_INVALID_FUNCTION, ERROR_IO_PENDING, ERROR_NOT_FOUND, ERROR_NO_MORE_ITEMS,
    ERROR_OPERATION_ABORTED, ERROR_TIMEOUT, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, NTSTATUS, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_OVERLAPPED, FILE_SHARE_MODE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};

mod diagnostics;
mod exchange;
pub use diagnostics::{access_probe, report_ids, transport_evidence, usb_inventory, ReportIds};
pub use exchange::diagnostic_exchange;

const HIDP_STATUS_SUCCESS: NTSTATUS = NTSTATUS(0x0011_0000);
const HID_LOCK_TIMEOUT_MS: u32 = 8000;
/// Standard HID Generic Device Controls usage page and Battery Strength usage.
const BATTERY_USAGE_PAGE: u16 = 0x06;
const BATTERY_USAGE: u16 = 0x20;
/// Bound the local read-only decoder probe so malformed huge report caps cannot
/// stall device discovery.
const MAX_PROBE_BYTES: usize = 4096;
/// Wait granted to the driver after a cancelled read so its buffers can be
/// reclaimed safely. Until this expires the operation may still be in flight.
const CANCEL_GRACE_MS: u32 = 2_000;
/// Upper bound for one feature/output transfer.
///
/// `HidD_SetFeature`/`HidD_GetFeature`/`WriteFile` on a synchronous handle can
/// block forever when a receiver is unplugged or a device stops answering,
/// which used to wedge the refresh worker and leave the tray icon frozen until
/// the program was restarted. These transfers now go through the overlapped
/// read handle with a bounded wait instead.
const HID_TRANSFER_TIMEOUT_MS: u32 = 2_000;

// The windows crate exposes the HID helpers but not the matching IOCTL codes,
// and there is no SDK header to borrow them from. These are the values from
// winapi's `hidclass.h` macros:
//   CTL_CODE(FILE_DEVICE_KEYBOARD, function, method, FILE_ANY_ACCESS)
//   IOCTL_HID_SET_FEATURE       = HID_IN_CTL_CODE!(100)  -> method 1
//   IOCTL_HID_GET_FEATURE       = HID_OUT_CTL_CODE!(100) -> method 2
//   IOCTL_HID_SET_OUTPUT_REPORT = HID_IN_CTL_CODE!(101)  -> method 1
const IOCTL_HID_SET_FEATURE: u32 = 0x000B_0191;
const IOCTL_HID_GET_FEATURE: u32 = 0x000B_0192;
const IOCTL_HID_SET_OUTPUT_REPORT: u32 = 0x000B_0195;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn output_report_buffer(data: &[u8], declared_len: u16) -> Result<Vec<u8>> {
    let size = if declared_len > 0 {
        usize::from(declared_len)
    } else {
        data.len()
    };
    if data.len() > size {
        return Err(BatteryTrayError::Invalid(format!(
            "Output 报文为 {} 字节，超过接口完整长度 {size}；本地拒绝，未执行传输",
            data.len()
        )));
    }
    let mut buffer = vec![0; size];
    buffer[..data.len()].copy_from_slice(data);
    Ok(buffer)
}

fn hid_error(operation: &str) -> BatteryTrayError {
    let error = std::io::Error::last_os_error();
    BatteryTrayError::HidOperation {
        operation: operation.to_owned(),
        code: error.raw_os_error().unwrap_or(0) as u32,
        message: error.to_string(),
    }
}

fn close_handle(handle: HANDLE) {
    if !handle.is_invalid() {
        // SAFETY: callers only pass handles they own; failure is non-fatal cleanup.
        if let Err(error) = unsafe { CloseHandle(handle) } {
            crate::diag_err!("关闭 HID 句柄失败：{error}");
        }
    }
}

/// Windows SetupAPI/HID backend.
#[derive(Debug, Default)]
pub struct WindowsHidBackend;

impl WindowsHidBackend {
    /// Creates a stateless Windows backend.
    pub fn new() -> Self {
        Self
    }
}

impl HidBackend for WindowsHidBackend {
    fn enumerate(&mut self) -> Result<Vec<HidInterface>> {
        enumerate_hid()
    }

    fn open(&mut self, interface: &HidInterface, options: OpenOptions) -> Result<Box<dyn HidDevice>> {
        WindowsHidDevice::open(interface, options).map(|device| Box::new(device) as Box<dyn HidDevice>)
    }

    fn lock(&mut self, key: &str, timeout_ms: u32) -> Result<Option<Box<dyn HidLock>>> {
        let timeout = if timeout_ms == 0 { HID_LOCK_TIMEOUT_MS } else { timeout_ms };
        NamedMutex::acquire(&hid_lock_name(key), timeout).map(|lock| lock.map(|item| Box::new(item) as Box<dyn HidLock>))
    }

    fn duplicate(&self) -> Self {
        // The backend keeps no state; the device handles live in
        // `WindowsHidDevice`, which is created per worker thread.
        Self
    }
}

/// Diagnostics never fall back to a potentially unbounded synchronous transfer.
#[derive(Default)]
pub struct DiagnosticHidBackend;
impl HidBackend for DiagnosticHidBackend {
    fn enumerate(&mut self) -> Result<Vec<HidInterface>> {
        enumerate_hid()
    }
    fn open(&mut self, interface: &HidInterface, options: OpenOptions) -> Result<Box<dyn HidDevice>> {
        let mut device = WindowsHidDevice::open(interface, options)?;
        if options.write && !device.can_transfer() {
            return Err(BatteryTrayError::HidOperation {
                operation: "bounded_overlapped_open".to_owned(),
                code: 50,
                message: "无法建立有超时的传输句柄；诊断不回退同步阻塞调用".to_owned(),
            });
        }
        device.bounded_only = true;
        Ok(Box::new(device))
    }
    fn lock(&mut self, key: &str, timeout_ms: u32) -> Result<Option<Box<dyn HidLock>>> {
        WindowsHidBackend::new().lock(key, timeout_ms)
    }
    fn duplicate(&self) -> Self {
        Self
    }
}

struct DeviceInfoSet(windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO);

impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        // SAFETY: the set was returned by SetupDiGetClassDevsW and is destroyed once.
        if let Err(error) = unsafe { SetupDiDestroyDeviceInfoList(self.0) } {
            crate::diag_err!("销毁 HID 枚举集合失败：{error}");
        }
    }
}

/// Enumerates present HID interfaces without requesting write access.
pub fn enumerate_hid() -> Result<Vec<HidInterface>> {
    enumerate_hid_diagnostics().map(|(interfaces, _)| interfaces)
}

/// Keep failed metadata opens visible to diagnostics instead of claiming absence.
pub fn enumerate_hid_diagnostics() -> Result<(Vec<HidInterface>, Vec<serde_json::Value>)> {
    // SAFETY: HidD_GetHidGuid has no parameters and returns a value-type GUID.
    let guid: GUID = unsafe { HidD_GetHidGuid() };
    // SAFETY: GUID remains alive for the call and no enumerator/window is used.
    let info = unsafe { SetupDiGetClassDevsW(Some(&guid), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) }
        .map_err(|error| BatteryTrayError::Hid(format!("SetupDiGetClassDevsW 失败：{error}")))?;
    if info.is_invalid() {
        return Err(hid_error("SetupDiGetClassDevsW 返回无效句柄"));
    }
    let info = DeviceInfoSet(info);
    let mut result = Vec::new();
    let mut failures = Vec::new();
    for index in 0_u32..4096 {
        // SAFETY: zero is a valid initial state for this POD SetupAPI structure.
        let mut data: SP_DEVICE_INTERFACE_DATA = unsafe { zeroed() };
        data.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        // SAFETY: `data` is initialized with its required size and remains live.
        match unsafe { SetupDiEnumDeviceInterfaces(info.0, None, &guid, index, &mut data) } {
            Ok(()) => {}
            // Use the error returned by SetupAPI rather than GetLastError, which
            // any intermediate call could have overwritten.
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NO_MORE_ITEMS.0) => break,
            Err(error) => return Err(BatteryTrayError::Hid(format!("SetupDiEnumDeviceInterfaces 失败：{error}"))),
        }
        let mut required = 0_u32;
        // SAFETY: the first sizing call intentionally passes no detail buffer.
        let sizing = unsafe { SetupDiGetDeviceInterfaceDetailW(info.0, &data, None, 0, Some(&mut required), None) };
        if let Err(error) = sizing {
            let _ = error;
        }
        if required < 8 {
            continue;
        }
        let mut raw = vec![0_u8; required as usize];
        let detail = raw.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        // SAFETY: `detail` points to `required` writable bytes. cbSize is the
        // documented fixed prefix size (8 on x64, 6 on x86).
        unsafe {
            (*detail).cbSize = if size_of::<usize>() == 8 { 8 } else { 6 };
        }
        // SAFETY: all pointers reference live buffers of the sizes supplied.
        if unsafe { SetupDiGetDeviceInterfaceDetailW(info.0, &data, Some(detail), required, None, None) }.is_err() {
            continue;
        }
        // SAFETY: SetupAPI returned a NUL-terminated path within `raw`.
        let path_ptr = unsafe { std::ptr::addr_of!((*detail).DevicePath).cast::<u16>() };
        let max_chars = (required as usize).saturating_sub(4) / 2;
        let mut length = 0_usize;
        while length < max_chars {
            // SAFETY: the scan is bounded by the allocated detail buffer.
            if unsafe { *path_ptr.add(length) } == 0 {
                break;
            }
            length += 1;
        }
        // SAFETY: `length` UTF-16 units were validated inside `raw`.
        let path = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(path_ptr, length) });
        match inspect_interface(&path) {
            Ok(Some(interface)) => result.push(interface),
            Ok(None) => {}
            Err(error) => {
                let lower = path.to_lowercase();
                let id = |prefix: &str| {
                    lower
                        .split(prefix)
                        .nth(1)
                        .and_then(|text| text.get(..4))
                        .and_then(|text| u16::from_str_radix(text, 16).ok())
                };
                use sha2::{Digest, Sha256};
                failures.push(serde_json::json!({"vid":id("vid_"),"pid":id("pid_"),"interface_id":format!("{:x}",Sha256::digest(lower.as_bytes())),"stage":"metadata_open_or_inspect","error":error.to_string(),"win32_code":error.win32_code(),"classification":crate::diagnostics::classify_code(error.win32_code())}));
            }
        }
    }
    Ok((result, failures))
}

fn open_raw(path: &str, access: u32, flags: FILE_FLAGS_AND_ATTRIBUTES) -> Result<HANDLE> {
    let path = wide(path);
    // SAFETY: path is NUL terminated and optional security/template pointers are null.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            access,
            FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0),
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    }
    .map_err(|error| BatteryTrayError::HidOperation {
        operation: "CreateFileW".to_owned(),
        code: (error.code().0 as u32) & 0xFFFF,
        message: error.to_string(),
    })?;
    if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
        return Err(hid_error("CreateFileW 失败"));
    }
    Ok(handle)
}

fn value_caps(preparsed: PHIDP_PREPARSED_DATA, report_type: HIDP_REPORT_TYPE, count: u16) -> Vec<HIDP_VALUE_CAPS> {
    if count == 0 {
        return Vec::new();
    }
    let mut caps = vec![HIDP_VALUE_CAPS::default(); usize::from(count)];
    let mut length = count;
    // SAFETY: `caps` has space for `count` entries, `length` is writable, and
    // `preparsed` is the live HID parser block owned by the calling function.
    let status = unsafe { HidP_GetValueCaps(report_type, caps.as_mut_ptr(), &mut length, preparsed) };
    if status != HIDP_STATUS_SUCCESS {
        return Vec::new();
    }
    caps.truncate(usize::from(length).min(caps.len()));
    caps
}

fn is_battery_strength_cap(cap: &HIDP_VALUE_CAPS) -> bool {
    if cap.UsagePage != BATTERY_USAGE_PAGE {
        return false;
    }
    if cap.IsRange.as_bool() {
        // SAFETY: the HID parser sets IsRange exactly when the Range member is valid.
        let range = unsafe { cap.Anonymous.Range };
        range.UsageMin <= BATTERY_USAGE && BATTERY_USAGE <= range.UsageMax
    } else {
        // SAFETY: the HID parser sets IsRange false exactly when NotRange is valid.
        (unsafe { cap.Anonymous.NotRange.Usage }) == BATTERY_USAGE
    }
}

/// Finds a numeric field's payload bit offset without touching the device.
/// The system HID parser exposes sizes and report IDs but not bit positions, so
/// ask HidP to decode a synthetic local buffer with one payload bit set at a
/// time. Only a contiguous run matching the declared size is accepted. The
/// caller supplies the native value reader; it must not use the probe buffer as
/// a report to send.
fn probe_report_bit_offset<F>(report_len: usize, report_id: u8, bit_size: u16, mut read_value: F) -> Option<u32>
where
    F: FnMut(&[u8]) -> Option<u32>,
{
    if report_len == 0 || !(1..=16).contains(&bit_size) {
        return None;
    }
    // Windows HID buffers always begin with the report-ID byte. Unnumbered
    // reports use a zero placeholder there, which must not be disturbed.
    let start_bit = 8_usize;
    let scan_bytes = report_len.min(MAX_PROBE_BYTES);
    let scan_end = scan_bytes.checked_mul(8)?;
    if scan_end <= start_bit {
        return None;
    }
    let mut probe = vec![0_u8; report_len];
    if report_id != 0 {
        probe[0] = report_id;
    }
    let mut found = 0_usize;
    let mut first = None;
    let mut last = None;
    for bit in start_bit..scan_end {
        let byte = bit / 8;
        let mask = 1_u8 << (bit % 8);
        probe[byte] |= mask;
        let observed = read_value(&probe);
        probe[byte] &= !mask;
        if observed.is_some_and(|value| value != 0) {
            found += 1;
            if first.is_none() {
                first = Some(bit);
            }
            last = Some(bit);
        }
    }
    let first = first?;
    let last = last?;
    let expected = usize::from(bit_size);
    if found != expected || last - first + 1 != expected {
        return None;
    }
    u32::try_from(first - start_bit).ok()
}

fn standard_battery_fields_from_preparsed(preparsed: PHIDP_PREPARSED_DATA) -> Vec<StandardBatteryField> {
    let mut caps = HIDP_CAPS::default();
    // SAFETY: `preparsed` is a live block from HidD_GetPreparsedData and `caps`
    // is writable for this call.
    let status = unsafe { HidP_GetCaps(preparsed, &mut caps) };
    if status != HIDP_STATUS_SUCCESS {
        return Vec::new();
    }
    let mut fields = Vec::new();
    // Prefer Feature reports: they can be fetched read-only on demand, whereas
    // an input-only battery report may arrive only when the device chooses.
    let reports = [
        (ReportKind::Feature, HidP_Feature, caps.FeatureReportByteLength, caps.NumberFeatureValueCaps),
        (ReportKind::Input, HidP_Input, caps.InputReportByteLength, caps.NumberInputValueCaps),
    ];
    for (kind, report_type, report_len, count) in reports {
        for cap in value_caps(preparsed, report_type, count) {
            // Windows' HID buffers include a zero ID placeholder for unnumbered
            // reports too, so the decoder's full-response offsets work for both.
            if cap.ReportCount != 1 || !is_battery_strength_cap(&cap) {
                continue;
            }
            if cap.LogicalMin != 0 || cap.LogicalMax != 100 {
                continue;
            }
            let Some(bit_offset) = probe_report_bit_offset(usize::from(report_len), cap.ReportID, cap.BitSize, |probe| {
                let mut value = 0_u32;
                // SAFETY: all buffers are alive for the duration of this call;
                // `preparsed` is valid and `probe` is a local synthetic report,
                // never device I/O.
                let status = unsafe {
                    HidP_GetUsageValue(
                        report_type,
                        BATTERY_USAGE_PAGE,
                        cap.LinkCollection,
                        BATTERY_USAGE,
                        &mut value,
                        preparsed,
                        probe,
                    )
                };
                (status == HIDP_STATUS_SUCCESS).then_some(value)
            }) else {
                continue;
            };
            let field = StandardBatteryField {
                report_kind: kind,
                report_id: cap.ReportID,
                bit_offset,
                bit_size: cap.BitSize,
                report_count: 1,
                logical_min: cap.LogicalMin,
                logical_max: cap.LogicalMax,
            };
            if field.layout().is_some() {
                fields.push(field);
            }
        }
    }
    fields
}

/// Discovers standard HID Generic Device Controls Battery Strength fields via
/// Windows' own HID parser. The handle is read-only and no report is sent to
/// the device: `HidP_GetUsageValue` only decodes synthetic local buffers to
/// locate the field's bits. A discovered profile is a suggestion and still
/// requires a normal live read plus user confirmation before saving.
pub fn standard_battery_fields(path: &str) -> Result<Vec<StandardBatteryField>> {
    let handle = open_raw(path, 0, FILE_FLAGS_AND_ATTRIBUTES(0))?;
    let mut preparsed = PHIDP_PREPARSED_DATA(0);
    let mut loaded = false;
    let result = (|| -> Result<Vec<StandardBatteryField>> {
        // SAFETY: `preparsed` is writable storage of the documented pointer type
        // and receives an allocation owned by this function on success.
        if !unsafe { HidD_GetPreparsedData(handle, &mut preparsed) }.as_bool() {
            return Err(hid_error("HidD_GetPreparsedData 失败"));
        }
        loaded = true;
        Ok(standard_battery_fields_from_preparsed(preparsed))
    })();
    let free_ok = if loaded {
        // SAFETY: `preparsed` was allocated by HidD and is freed exactly once.
        unsafe { HidD_FreePreparsedData(preparsed) }.as_bool()
    } else {
        true
    };
    let outcome = if loaded && !free_ok {
        match result {
            Err(error) => Err(error),
            Ok(_) => Err(hid_error("HidD_FreePreparsedData 失败")),
        }
    } else {
        result
    };
    close_handle(handle);
    outcome
}

fn device_string(handle: HANDLE, which: &str) -> String {
    let mut buffer = [0_u16; 256];
    let bytes = (buffer.len() * size_of::<u16>()) as u32;
    // SAFETY: buffer is writable for `bytes`; each HidD string function has the
    // same handle/buffer/size contract and does not retain the pointer.
    let ok = unsafe {
        match which {
            "product" => HidD_GetProductString(handle, buffer.as_mut_ptr().cast(), bytes),
            "manufacturer" => HidD_GetManufacturerString(handle, buffer.as_mut_ptr().cast(), bytes),
            "serial" => HidD_GetSerialNumberString(handle, buffer.as_mut_ptr().cast(), bytes),
            _ => return String::new(),
        }
    };
    if !ok.as_bool() {
        return String::new();
    }
    let length = buffer.iter().position(|value| *value == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

fn interface_number(path: &str) -> i16 {
    let lower = path.to_lowercase();
    let Some(position) = lower.find("&mi_") else {
        return -1;
    };
    lower
        .get(position + 4..position + 6)
        .and_then(|value| i16::from_str_radix(value, 16).ok())
        .unwrap_or(-1)
}

fn inspect_interface(path: &str) -> Result<Option<HidInterface>> {
    let handle = open_raw(path, 0, FILE_FLAGS_AND_ATTRIBUTES(0))?;
    let result = (|| -> Result<Option<HidInterface>> {
        // SAFETY: zeroed attributes with Size initialized is required by HID.
        let mut attributes: HIDD_ATTRIBUTES = unsafe { zeroed() };
        attributes.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
        // SAFETY: handle and attributes are valid for this call.
        if !unsafe { HidD_GetAttributes(handle, &mut attributes) }.as_bool() {
            return Err(hid_error("HidD_GetAttributes"));
        }
        let mut preparsed = PHIDP_PREPARSED_DATA(0);
        // SAFETY: preparsed points to writable storage of the required type.
        if !unsafe { HidD_GetPreparsedData(handle, &mut preparsed) }.as_bool() {
            return Err(hid_error("HidD_GetPreparsedData"));
        }
        // SAFETY: zero is the documented initial value for HIDP_CAPS.
        let mut caps: HIDP_CAPS = unsafe { zeroed() };
        // SAFETY: preparsed and caps are valid values; HidP does not retain caps.
        let status = unsafe { HidP_GetCaps(preparsed, &mut caps) };
        // SAFETY: preparsed was allocated by HidD and is freed exactly once.
        if !unsafe { HidD_FreePreparsedData(preparsed) }.as_bool() {
            return Err(hid_error("HidD_FreePreparsedData 失败"));
        }
        if status != HIDP_STATUS_SUCCESS {
            return Err(BatteryTrayError::Hid(format!("HidP_GetCaps NTSTATUS={:#x}", status.0)));
        }
        Ok(Some(HidInterface {
            path: path.to_owned(),
            vendor_id: attributes.VendorID,
            product_id: attributes.ProductID,
            product: device_string(handle, "product"),
            manufacturer: device_string(handle, "manufacturer"),
            serial: device_string(handle, "serial"),
            usage_page: caps.UsagePage,
            usage: caps.Usage,
            input_len: caps.InputReportByteLength,
            output_len: caps.OutputReportByteLength,
            feature_len: caps.FeatureReportByteLength,
            interface_number: interface_number(path),
        }))
    })();
    close_handle(handle);
    result
}

/// One overlapped read whose completion may outlive the call that started it.
///
/// `OVERLAPPED` and the report buffer must stay at a stable address until the
/// kernel signals completion. Keeping them on the heap lets the device retain
/// ownership after a timeout instead of freeing stack memory the driver may
/// still write to.
struct PendingRead {
    overlapped: Box<OVERLAPPED>,
    buffer: Vec<u8>,
}

impl PendingRead {
    fn new(event: HANDLE, size: usize) -> Self {
        // SAFETY: OVERLAPPED is a POD structure where all-zero means "no file
        // offset"; the event is assigned immediately afterwards.
        let mut overlapped: Box<OVERLAPPED> = Box::new(unsafe { zeroed() });
        overlapped.hEvent = event;
        Self { overlapped, buffer: vec![0_u8; size] }
    }
}

/// Result of checking a pending overlapped read without blocking.
enum ReapOutcome {
    /// The operation finished and its buffers can be released.
    Completed,
    /// The driver still owns the buffers; they must not be freed.
    Pending(PendingRead),
}

/// Which buffers a feature/output transfer exposes to the driver.
#[derive(Clone, Copy)]
enum TransferKind {
    /// The report is input-only; nothing is returned.
    Send,
    /// The report ID goes in and the driver fills the same buffer.
    Receive,
    Interrupt,
}

/// One overlapped feature/output transfer whose buffers may outlive the call.
///
/// Same reasoning as [`PendingRead`]: the kernel keeps writing into these
/// buffers after a timeout, so they live on the heap and are leaked rather than
/// freed while the driver still owns them.
struct PendingTransfer {
    overlapped: Box<OVERLAPPED>,
    buffer: Box<[u8]>,
}

impl PendingTransfer {
    fn new(event: HANDLE, size: usize) -> Self {
        // SAFETY: OVERLAPPED is a POD structure where all-zero means "no file
        // offset"; the event is assigned immediately afterwards.
        let mut overlapped: Box<OVERLAPPED> = Box::new(unsafe { zeroed() });
        overlapped.hEvent = event;
        Self { overlapped, buffer: vec![0_u8; size].into_boxed_slice() }
    }
}

struct WindowsHidDevice {
    interface: HidInterface,
    write_handle: HANDLE,
    /// Overlapped handle used for feature/output transfers. It is separate from
    /// `write_handle` because that one has to stay synchronous for the
    /// `WriteFile`/`HidD_*` fallbacks; invalid when it could not be opened.
    transfer_handle: HANDLE,
    /// Event that bounds feature/output transfers; invalid alongside
    /// `transfer_handle`.
    transfer_event: HANDLE,
    read_handle: HANDLE,
    event: HANDLE,
    last_error: u32,
    bounded_only: bool,
    pending: Option<PendingRead>,
    prearmed: bool,
    pending_transfer: Option<PendingTransfer>,
}

// SAFETY: the device is used by one protocol worker at a time. Kernel handles
// can be moved to that worker; methods still require `&mut self`.
unsafe impl Send for WindowsHidDevice {}

impl WindowsHidDevice {
    fn open(interface: &HidInterface, options: OpenOptions) -> Result<Self> {
        let access = if options.write { GENERIC_READ.0 | GENERIC_WRITE.0 } else { 0 };
        let write_handle = open_raw(&interface.path, access, FILE_FLAGS_AND_ATTRIBUTES(0))?;
        let mut device = Self {
            interface: interface.clone(),
            write_handle,
            transfer_handle: HANDLE::default(),
            transfer_event: HANDLE::default(),
            read_handle: HANDLE::default(),
            event: HANDLE::default(),
            last_error: 0,
            bounded_only: false,
            pending: None,
            prearmed: false,
            pending_transfer: None,
        };
        if options.write {
            // A failed open is not fatal: the transfer helpers fall back to the
            // synchronous handle, which keeps the old behaviour as a last
            // resort instead of turning a slow device into an error.
            if let Ok(handle) = open_raw(&interface.path, access, FILE_FLAG_OVERLAPPED) {
                // SAFETY: no security attributes or name; manual reset is
                // required so the event stays unset until the driver signals.
                match unsafe { CreateEventW(None, true, false, None) } {
                    Ok(event) => {
                        device.transfer_handle = handle;
                        device.transfer_event = event;
                    }
                    Err(error) => {
                        crate::diag_err!("为 HID 传输创建事件失败：{error}");
                        close_handle(handle);
                    }
                }
            }
        }
        if options.read {
            // On failure `device` is dropped and its Drop impl closes every
            // handle exactly once; closing manually would double-close.
            device.read_handle = open_raw(&interface.path, GENERIC_READ.0, FILE_FLAG_OVERLAPPED)?;
            // SAFETY: no security attributes or name; manual reset is required.
            let event = unsafe { CreateEventW(None, true, false, None) }.map_err(|error| BatteryTrayError::HidOperation {
                operation: "CreateEventW".to_owned(),
                code: (error.code().0 as u32) & 0xFFFF,
                message: error.to_string(),
            })?;
            device.event = event;
        }
        Ok(device)
    }

    fn remember_error(&mut self) {
        // SAFETY: called immediately after the failed Win32 operation.
        self.last_error = unsafe { GetLastError() }.0;
    }

    /// Checks a previously abandoned read without blocking.
    fn reap(&self, pending: PendingRead) -> ReapOutcome {
        // SAFETY: the event belongs to this device and the timeout is zero.
        let status = unsafe { WaitForSingleObject(self.event, 0) };
        if status != WAIT_OBJECT_0 {
            return ReapOutcome::Pending(pending);
        }
        let mut read = 0_u32;
        // SAFETY: the overlapped structure and counter stay alive for the call;
        // `false` keeps this non-blocking because the event is signalled.
        if unsafe { GetOverlappedResult(self.read_handle, &*pending.overlapped, &mut read, false) }.is_err() {
            return ReapOutcome::Completed;
        }
        ReapOutcome::Completed
    }

    /// Cancels an in-flight read and gives the driver a bounded grace period.
    ///
    /// Returns the buffers when the kernel has not completed the operation yet;
    /// the caller must keep them alive instead of freeing them.
    fn abandon(&self, pending: PendingRead) -> Option<PendingRead> {
        // SAFETY: cancels exactly the operation identified by this OVERLAPPED.
        match unsafe { CancelIoEx(self.read_handle, Some(&*pending.overlapped)) } {
            Ok(()) => {}
            // The operation already completed before the cancel arrived.
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => {}
            Err(error) => crate::diag_err!("CancelIoEx 失败：{error}"),
        }
        // SAFETY: bounded wait for the cancellation to be observed.
        if unsafe { WaitForSingleObject(self.event, CANCEL_GRACE_MS) } == WAIT_OBJECT_0 {
            let mut read = 0_u32;
            // SAFETY: drains the completion so the buffers can be dropped.
            // A cancelled operation reports ERROR_OPERATION_ABORTED, which is
            // the expected outcome here rather than a failure.
            match unsafe { GetOverlappedResult(self.read_handle, &*pending.overlapped, &mut read, false) } {
                Ok(()) => {}
                Err(error) if error.code() == HRESULT::from_win32(ERROR_OPERATION_ABORTED.0) => {}
                Err(error) => crate::diag_err!("清理已取消的 HID 读请求失败：{error}"),
            }
            None
        } else {
            Some(pending)
        }
    }

    /// Whether bounded feature/output transfers are available on this device.
    fn can_transfer(&self) -> bool {
        !self.transfer_handle.is_invalid() && !self.transfer_event.is_invalid()
    }

    /// Checks a previously abandoned transfer without blocking.
    fn reap_transfer(&self, pending: PendingTransfer) -> TransferOutcome {
        // SAFETY: the event belongs to this device and the timeout is zero.
        let status = unsafe { WaitForSingleObject(self.transfer_event, 0) };
        if status != WAIT_OBJECT_0 {
            return TransferOutcome::Pending(pending);
        }
        let mut count = 0_u32;
        // SAFETY: the overlapped structure and counter stay alive for the call;
        // `false` keeps this non-blocking because the event is signalled.
        match unsafe { GetOverlappedResult(self.transfer_handle, &*pending.overlapped, &mut count, false) } {
            Ok(()) => TransferOutcome::Completed,
            // A cancelled transfer reports this, which still means the buffers
            // are free.
            Err(_) => TransferOutcome::Completed,
        }
    }

    /// Cancels an in-flight transfer and gives the driver a bounded grace period.
    ///
    /// Returns the buffers when the kernel has not completed the operation yet;
    /// the caller must keep them alive instead of freeing them.
    fn abandon_transfer(&self, pending: PendingTransfer) -> Option<PendingTransfer> {
        // SAFETY: cancels exactly the operation identified by this OVERLAPPED.
        match unsafe { CancelIoEx(self.transfer_handle, Some(&*pending.overlapped)) } {
            Ok(()) => {}
            // The operation already completed before the cancel arrived.
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => {}
            Err(error) => crate::diag_err!("CancelIoEx（传输）失败：{error}"),
        }
        // SAFETY: bounded wait for the cancellation to be observed.
        if unsafe { WaitForSingleObject(self.transfer_event, CANCEL_GRACE_MS) } == WAIT_OBJECT_0 {
            let mut count = 0_u32;
            // SAFETY: drains the completion so the buffers can be dropped.
            // A cancelled operation reports ERROR_OPERATION_ABORTED, which is
            // the expected outcome here rather than a failure.
            match unsafe { GetOverlappedResult(self.transfer_handle, &*pending.overlapped, &mut count, false) } {
                Ok(()) => {}
                Err(error) if error.code() == HRESULT::from_win32(ERROR_OPERATION_ABORTED.0) => {}
                Err(error) => crate::diag_err!("清理已取消的 HID 传输失败：{error}"),
            }
            None
        } else {
            Some(pending)
        }
    }

    /// Runs one bounded feature/output transfer on the overlapped handle.
    ///
    /// Returns the byte count the driver reported. `None` means the transfer
    /// failed, timed out, or a previous one is still owned by the driver;
    /// `last_error` then holds the reason, so callers can tell a timeout apart
    /// from a request the device simply does not support.
    fn transfer(&mut self, kind: TransferKind, code: u32, buffer: &mut [u8]) -> Option<u32> {
        if !self.can_transfer() {
            return None;
        }
        // Only one transfer may be outstanding: the driver owns the buffers of
        // an abandoned one until it signals completion.
        if let Some(pending) = self.pending_transfer.take() {
            match self.reap_transfer(pending) {
                TransferOutcome::Pending(pending) => {
                    self.pending_transfer = Some(pending);
                    self.last_error = 258;
                    return None;
                }
                TransferOutcome::Completed => {}
            }
        }
        let mut pending = PendingTransfer::new(self.transfer_event, buffer.len());
        pending.buffer.copy_from_slice(buffer);
        // SAFETY: resets the valid event before starting a new overlapped call.
        if let Err(error) = unsafe { ResetEvent(self.transfer_event) } {
            self.last_error = (error.code().0 as u32) & 0xFFFF;
            return None;
        }
        let size = buffer.len() as u32;
        let mut returned = 0_u32;
        let pointer = pending.buffer.as_mut_ptr().cast::<c_void>();
        let (output, output_size) = match kind {
            TransferKind::Send | TransferKind::Interrupt => (None, 0),
            TransferKind::Receive => (Some(pointer), size),
        };
        // SAFETY: `pending.buffer` owns `size` bytes at this stable heap
        // address and stays alive until the operation completes; `pointer`
        // points into that same buffer.
        let immediate = unsafe {
            if matches!(kind, TransferKind::Interrupt) {
                WriteFile(self.transfer_handle, Some(&pending.buffer), Some(&mut returned), Some(&mut *pending.overlapped))
            } else {
                DeviceIoControl(
                    self.transfer_handle,
                    code,
                    Some(pointer.cast_const()),
                    size,
                    output,
                    output_size,
                    Some(&mut returned),
                    Some(&mut *pending.overlapped),
                )
            }
        };
        // Report transfers can complete inline: SET_FEATURE does exactly that on
        // real hardware instead of returning ERROR_IO_PENDING.
        if immediate.is_ok() {
            if matches!(kind, TransferKind::Interrupt) && returned != size {
                self.last_error = 29;
                return None;
            }
            buffer.copy_from_slice(&pending.buffer);
            return Some(returned);
        }
        // SAFETY: read this thread's error immediately after DeviceIoControl.
        let error = unsafe { GetLastError() };
        if error != ERROR_IO_PENDING {
            self.last_error = error.0;
            return None;
        }
        // SAFETY: waits on the transfer's event with a bounded timeout.
        let status = unsafe { WaitForSingleObject(self.transfer_event, HID_TRANSFER_TIMEOUT_MS) };
        if status == WAIT_OBJECT_0 {
            let mut count = 0_u32;
            // SAFETY: the overlapped structure and counter are still valid.
            if unsafe { GetOverlappedResult(self.transfer_handle, &*pending.overlapped, &mut count, false) }.is_err() {
                self.remember_error();
                return None;
            }
            buffer.copy_from_slice(&pending.buffer);
            if matches!(kind, TransferKind::Interrupt) && count != size {
                self.last_error = 29;
                return None;
            }
            return Some(count);
        }
        // Timeout or wait failure: cancel, then keep the buffers if the driver
        // has not completed yet. They stay reachable through the device.
        if let Some(pending) = self.abandon_transfer(pending) {
            self.pending_transfer = Some(pending);
        }
        self.last_error = ERROR_TIMEOUT.0;
        None
    }
}

/// Result of checking a pending overlapped transfer without blocking.
enum TransferOutcome {
    /// The operation finished and its buffers can be released.
    Completed,
    /// The driver still owns the buffers; they must not be freed.
    Pending(PendingTransfer),
}

impl Drop for WindowsHidDevice {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            if !self.read_handle.is_invalid() && !self.event.is_invalid() {
                if let Some(pending) = self.abandon(pending) {
                    // The kernel may still write into these buffers. Leaking
                    // them is the only alternative to a use-after-free.
                    crate::diag_warn!("HID 读请求在关闭时仍未完成，保留缓冲区以避免悬垂写入");
                    let _leaked = Box::leak(Box::new(pending));
                }
            }
        }
        if let Some(pending) = self.pending_transfer.take() {
            if !self.transfer_handle.is_invalid() && !self.transfer_event.is_invalid() {
                // SAFETY: cancels only the transfer this device started; the
                // overlapped buffer outlives the call.
                let cancelled = unsafe { CancelIoEx(self.transfer_handle, Some(&*pending.overlapped)) };
                if let Err(error) = cancelled {
                    crate::diag_err!("关闭时取消失败的 HID 传输：{error}");
                }
                // SAFETY: bounded wait so shutdown cannot hang on a stuck driver.
                if unsafe { WaitForSingleObject(self.transfer_event, CANCEL_GRACE_MS) } != WAIT_OBJECT_0 {
                    crate::diag_warn!("HID 传输在关闭时仍未完成，保留缓冲区以避免悬垂写入");
                    let _leaked = Box::leak(Box::new(pending));
                }
            }
        }
        close_handle(self.transfer_event);
        close_handle(self.transfer_handle);
        close_handle(self.event);
        close_handle(self.read_handle);
        close_handle(self.write_handle);
    }
}

// Never decode the zero-filled tail of a short IOCTL response as battery data.
fn feature_response(mut buffer: Vec<u8>, returned: u32) -> Option<Vec<u8>> {
    buffer.truncate(returned as usize);
    (!buffer.is_empty()).then_some(buffer)
}

impl WindowsHidDevice {
    fn arm_query_input(&mut self) -> Result<Option<Vec<u8>>> {
        let d = self;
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
    fn poll_query_input(&mut self, timeout_ms: u32) -> Result<Option<Vec<u8>>> {
        let d = self;
        let Some(pending) = d.pending.take() else {
            return Ok(None);
        };
        // SAFETY: the event belongs to the outstanding read. Diagnostics poll with zero timeout.
        let status = unsafe { WaitForSingleObject(d.event, timeout_ms) };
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
}
impl HidDevice for WindowsHidDevice {
    fn prepare_input(&mut self) -> Result<()> {
        self.last_error = 0;
        self.prearmed = false;
        for _ in 0..8 {
            if self.arm_query_input()?.is_none() {
                self.prearmed = true;
                return Ok(());
            }
        }
        Err(BatteryTrayError::Hid("发送前输入队列持续有包；未发送".into()))
    }
    fn write_interrupt(&mut self, data: &[u8]) -> Result<bool> {
        self.last_error = 0;
        if !self.can_transfer() {
            self.last_error = 50;
            return Err(BatteryTrayError::HidOperation {
                operation: "bounded_overlapped_open".into(),
                code: self.last_error,
                message: "无法建立有超时的 WriteFile 句柄，未发送".into(),
            });
        }
        let mut buffer = output_report_buffer(data, self.interface.output_len).inspect_err(|_| self.last_error = 87)?;
        Ok(self.transfer(TransferKind::Interrupt, 0, &mut buffer).is_some())
    }
    fn set_feature(&mut self, data: &[u8]) -> Result<bool> {
        self.last_error = 0;
        let size = if self.interface.feature_len > 0 {
            usize::from(self.interface.feature_len)
        } else {
            data.len()
        };
        if data.len() > size {
            return Ok(false);
        }
        let mut buffer = vec![0_u8; size];
        buffer[..data.len()].copy_from_slice(data);
        if self.can_transfer() {
            if self
                .transfer(TransferKind::Send, IOCTL_HID_SET_FEATURE, &mut buffer)
                .is_some()
            {
                return Ok(true);
            }
            // Anything but "this device does not implement the IOCTL" is a real
            // failure; retrying synchronously would block without a bound.
            if self.bounded_only || self.last_error != ERROR_INVALID_FUNCTION.0 {
                return Ok(false);
            }
        }
        // SAFETY: buffer is writable for exactly `size` bytes and is not retained.
        let ok = unsafe { HidD_SetFeature(self.write_handle, buffer.as_mut_ptr().cast(), size as u32) };
        if !ok.as_bool() {
            self.remember_error();
        }
        Ok(ok.as_bool())
    }

    fn get_feature(&mut self, length: Option<usize>, report_id: u8) -> Result<Option<Vec<u8>>> {
        self.last_error = 0;
        let size = length
            .filter(|value| *value > 0)
            .unwrap_or(usize::from(self.interface.feature_len));
        if size == 0 {
            return Err(BatteryTrayError::Hid("Feature 报告长度为 0".into()));
        }
        let mut buffer = vec![0_u8; size];
        buffer[0] = report_id;
        if self.can_transfer() {
            // The IOCTL takes the report ID in the input buffer and lets the
            // driver fill the very same buffer, so `buffer` is both.
            if let Some(count) = self.transfer(TransferKind::Receive, IOCTL_HID_GET_FEATURE, &mut buffer) {
                return Ok(feature_response(buffer, count));
            }
            if self.bounded_only || self.last_error != ERROR_INVALID_FUNCTION.0 {
                return Ok(None);
            }
        }
        // SAFETY: buffer has `size` writable bytes and report ID is initialized.
        let ok = unsafe { HidD_GetFeature(self.write_handle, buffer.as_mut_ptr().cast(), size as u32) };
        if !ok.as_bool() {
            self.remember_error();
            return Ok(None);
        }
        self.last_error = 0; // The synchronous fallback succeeded.
        Ok(Some(buffer))
    }

    fn write_output(&mut self, data: &[u8]) -> Result<bool> {
        self.last_error = 0;
        let mut buffer = output_report_buffer(data, self.interface.output_len).inspect_err(|_| self.last_error = 87)?;
        if self.can_transfer() {
            if self
                .transfer(TransferKind::Send, IOCTL_HID_SET_OUTPUT_REPORT, &mut buffer)
                .is_some()
            {
                return Ok(true);
            }
            if self.bounded_only || self.last_error != ERROR_INVALID_FUNCTION.0 {
                return Ok(false);
            }
        }
        let mut written = 0_u32;
        // SAFETY: buffer owns its readable bytes; synchronous handle means
        // no OVERLAPPED pointer is required.
        let result = unsafe { WriteFile(self.write_handle, Some(&buffer), Some(&mut written), None) };
        if result.is_err() {
            self.remember_error();
            return Ok(false);
        }
        Ok(true)
    }

    fn read_input(&mut self, timeout_ms: u32) -> Result<Option<Vec<u8>>> {
        if self.prearmed {
            self.last_error = 0;
            let result = self.poll_query_input(timeout_ms);
            if self.pending.is_none() {
                self.prearmed = false;
            }
            return result;
        }
        self.last_error = 0;
        if self.read_handle.is_invalid() || self.event.is_invalid() {
            return Ok(None);
        }
        // A timed-out read may still be owned by the driver. Starting a second
        // read on the same handle would give it two outstanding operations, so
        // wait for the abandoned one to finish first.
        if let Some(pending) = self.pending.take() {
            match self.reap(pending) {
                ReapOutcome::Pending(pending) => {
                    self.pending = Some(pending);
                    self.last_error = 258;
                    return Ok(None);
                }
                // Data from an earlier request is stale; discard and re-read.
                ReapOutcome::Completed => {}
            }
        }
        let size = if self.interface.input_len > 0 {
            usize::from(self.interface.input_len)
        } else {
            64
        };
        let mut pending = PendingRead::new(self.event, size);
        let mut read = 0_u32;
        // SAFETY: resets the valid event before starting a new overlapped read.
        if let Err(error) = unsafe { ResetEvent(self.event) } {
            return Err(BatteryTrayError::HidOperation {
                operation: "ResetEvent".to_owned(),
                code: (error.code().0 as u32) & 0xFFFF,
                message: error.to_string(),
            });
        }
        // SAFETY: the buffers are owned by `pending` and stay at a stable heap
        // address for as long as the operation may be in flight.
        let immediate =
            unsafe { ReadFile(self.read_handle, Some(&mut pending.buffer), Some(&mut read), Some(&mut *pending.overlapped)) };
        if immediate.is_ok() {
            let mut buffer = pending.buffer;
            buffer.truncate(read as usize);
            return Ok(Some(buffer));
        }
        // SAFETY: read this thread's error immediately after ReadFile.
        let error = unsafe { GetLastError() };
        if error != ERROR_IO_PENDING {
            self.last_error = error.0;
            return Ok(None);
        }
        // SAFETY: waits on the operation's event with the caller's timeout.
        let status = unsafe { WaitForSingleObject(self.event, timeout_ms) };
        if status == WAIT_OBJECT_0 {
            let mut count = 0_u32;
            // SAFETY: the overlapped structure and counter are still valid.
            if unsafe { GetOverlappedResult(self.read_handle, &*pending.overlapped, &mut count, false) }.is_err() {
                self.remember_error();
                return Ok(None);
            }
            let mut buffer = pending.buffer;
            buffer.truncate(count as usize);
            return Ok(Some(buffer));
        }
        // Timeout or wait failure: cancel, then keep the buffers if the driver
        // has not completed yet. They stay reachable through `self.pending`.
        if let Some(pending) = self.abandon(pending) {
            self.pending = Some(pending);
        }
        self.last_error = 258;
        Ok(None)
    }

    fn last_error(&self) -> u32 {
        self.last_error
    }
}

#[cfg(test)]
mod tests {
    use super::probe_report_bit_offset;

    #[test]
    fn feature_uses_only_bytes_returned_by_the_driver() {
        assert_eq!(super::feature_response(vec![4, 0, 0, 0], 0), None);
        assert_eq!(super::feature_response(vec![4, 1, 0, 0], 2), Some(vec![4, 1]));
        assert_eq!(super::feature_response(vec![4, 0, 0, 0], 4), Some(vec![4, 0, 0, 0]));
    }

    #[test]
    fn output_padding_and_local_oversize_rejection_are_distinct() -> crate::error::Result<()> {
        let mut short = vec![0; 21];
        short[..3].copy_from_slice(&[3, 0x12, 7]);
        let padded = super::output_report_buffer(&short, 64)?;
        assert_eq!(padded.len(), 64);
        assert_eq!(padded, super::output_report_buffer(&padded, 64)?);
        let error = super::output_report_buffer(&[0; 70], 64)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(error.contains("本地拒绝") && error.contains("70") && error.contains("64"));
        Ok(())
    }

    fn bits_at(probe: &[u8], first_bit: usize, bit_size: u16) -> u32 {
        let mut value = 0_u32;
        for index in 0..usize::from(bit_size) {
            let bit = first_bit + index;
            if bit / 8 >= probe.len() {
                return 0;
            }
            if probe[bit / 8] & (1 << (bit % 8)) != 0 {
                value |= 1 << index;
            }
        }
        value
    }

    #[test]
    fn probe_derives_payload_offset_after_report_id_and_rejects_partial_fields() {
        let fields = [
            (8_usize, 4_u8, 7_u16, 16_usize, Some(8_u32)),
            (8, 4, 16, 20, Some(12)),
            // ID 0 also has a leading placeholder byte; offsets exclude it too.
            (6, 0, 16, 16, Some(8)),
            // A 16-bit field at the end of a 3-byte numbered report is truncated.
            (3, 1, 16, 16, None),
        ];
        for (report_len, report_id, bit_size, first_bit, expected) in fields {
            let offset =
                probe_report_bit_offset(report_len, report_id, bit_size, |probe| Some(bits_at(probe, first_bit, bit_size)));
            assert_eq!(offset, expected, "length={report_len} id={report_id} bit={first_bit}");
        }
    }

    #[test]
    fn probe_rejects_bits_that_are_not_one_contiguous_field() {
        assert_eq!(probe_report_bit_offset(8, 3, 8, |_| Some(0)), None);
        assert_eq!(
            probe_report_bit_offset(8, 3, 8, |probe| {
                let set = probe.iter().filter(|byte| **byte != 0).count();
                (set != 0).then_some(1)
            }),
            None
        );
        assert_eq!(
            probe_report_bit_offset(8, 3, 8, |probe| { (bits_at(probe, 16, 7) != 0).then_some(1) }),
            None // The native parser returned 7 bits for an 8-bit field: never guess.
        );
    }
}
