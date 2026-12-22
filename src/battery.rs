//! Reading scheduler and platform-independent HID query protocols.
//!
//! `BatteryReader` enumerates interfaces through `HidBackend`, opens devices
//! through `HidDevice`, applies each `DeviceProfile` (generic/exchange/event
//! paths), retries transient failures, caches the last good percent, and
//! returns `Reading`s. Windows implementations live in `platform::hid`.
use crate::config::ConfigStore;
use crate::error::{BatteryTrayError, Result};
use crate::profiles::{enabled_profiles, DeviceProfile, EXCHANGE_READ_MODES, EXCHANGE_WRITE_MODES};
use crate::protocol::{decode_generic_response, parse_hex, response_matches, Reading, ReadingStatus};
use chrono::{DateTime, Local};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a second process may wait for a device already being queried.
///
/// The panel no longer reads HID while the tray runs, so contention is rare;
/// a short wait avoids freezing a window for eight seconds on a stale lock.
const DEVICE_LOCK_TIMEOUT_MS: u32 = 2500;

/// Pause between polls when a read reported "nothing yet".
///
/// `read_input` returns `Ok(None)` immediately while the driver still owns the
/// previous request, so the polling loops below used to spin a whole core for
/// the length of the timeout.
const READ_POLL_BACKOFF_MS: u32 = 10;

/// Windows error codes that are worth a second attempt.
///
/// Anything else — a refused handle, a rejected report, a broken request — is
/// reproduced identically by the retry, which then only doubles the cost of the
/// refresh (another open, another settle delay, another timeout).
const TRANSIENT_ERRORS: [u32; 7] = [
    21,   // ERROR_NOT_READY
    31,   // ERROR_GEN_FAILURE
    170,  // ERROR_BUSY
    258,  // ERROR_NO_MORE_ITEMS, used here for "the driver still owns the read"
    995,  // ERROR_OPERATION_ABORTED
    1167, // ERROR_DEVICE_NOT_CONNECTED
    1460, // ERROR_TIMEOUT, reported by the overlapped IOCTL path
];

/// Description of one present HID interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidInterface {
    /// Windows device-interface path.
    pub path: String,
    /// USB vendor ID.
    pub vendor_id: u16,
    /// USB product ID.
    pub product_id: u16,
    /// Product string.
    pub product: String,
    /// Manufacturer string.
    pub manufacturer: String,
    /// Serial string kept only in memory.
    pub serial: String,
    /// HID usage page.
    pub usage_page: u16,
    /// HID usage.
    pub usage: u16,
    /// Input report byte length.
    pub input_len: u16,
    /// Output report byte length.
    pub output_len: u16,
    /// Feature report byte length.
    pub feature_len: u16,
    /// USB interface number, or -1 when unavailable.
    pub interface_number: i16,
}

impl HidInterface {
    /// Returns `VID:PID` in uppercase hexadecimal.
    pub fn vid_pid(&self) -> String {
        format!("{:04X}:{:04X}", self.vendor_id, self.product_id)
    }

    /// Returns a compact display label.
    pub fn label(&self) -> String {
        let name = if !self.product.is_empty() {
            &self.product
        } else if !self.manufacturer.is_empty() {
            &self.manufacturer
        } else {
            "HID 设备"
        };
        format!("{name} ({})", self.vid_pid())
    }
}

/// Access mode used when opening an interface.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenOptions {
    /// Open a command/feature handle with write access.
    pub write: bool,
    /// Open a separate overlapped input handle.
    pub read: bool,
}

/// Abstract HID report device used by protocol code and fake-device tests.
pub trait HidDevice: Send {
    /// Arms input before a query; unsupported backends fail explicitly.
    fn prepare_input(&mut self) -> Result<()> {
        Err(crate::error::BatteryTrayError::Invalid("prearm unsupported".into()))
    }
    /// Explicit interrupt output without transport fallback.
    fn write_interrupt(&mut self, _data: &[u8]) -> Result<bool> {
        Err(crate::error::BatteryTrayError::Invalid("interrupt unsupported".into()))
    }
    /// Sends a feature report.
    fn set_feature(&mut self, data: &[u8]) -> Result<bool>;
    /// Reads a feature report, including its report ID.
    fn get_feature(&mut self, length: Option<usize>, report_id: u8) -> Result<Option<Vec<u8>>>;
    /// Writes an output report.
    fn write_output(&mut self, data: &[u8]) -> Result<bool>;
    /// Reads one input report with a timeout.
    fn read_input(&mut self, timeout_ms: u32) -> Result<Option<Vec<u8>>>;
    /// Returns the last Windows error code, when available.
    fn last_error(&self) -> u32 {
        0
    }
}

/// RAII marker for a held per-device cross-process lock.
///
/// Deliberately not `Send`: a Windows mutex must be released by the thread that
/// acquired it, so the lock cannot be moved across threads.
pub trait HidLock {}

/// Platform backend used by [`BatteryReader`].
pub trait HidBackend: Send {
    /// Enumerates present interfaces.
    fn enumerate(&mut self) -> Result<Vec<HidInterface>>;
    /// Opens an interface.
    fn open(&mut self, interface: &HidInterface, options: OpenOptions) -> Result<Box<dyn HidDevice>>;
    /// Attempts to acquire a device lock before timeout.
    fn lock(&mut self, key: &str, timeout_ms: u32) -> Result<Option<Box<dyn HidLock>>>;
    /// Creates an independent backend for another thread.
    ///
    /// A device is queried, and its lock released, on the thread that opened it,
    /// so a parallel refresh needs one backend per worker instead of sharing
    /// one. Stateful backends should hand out a handle to their shared state.
    fn duplicate(&self) -> Self
    where
        Self: Sized;
}

/// One successful percentage, kept so an idle device still shows a number.
#[derive(Debug, Clone)]
struct CachedReading {
    percent: u8,
    updated: DateTime<Local>,
    acquired: Instant,
}

/// Process-local cache of the last successful percentage per device key.
///
/// Sleep, offline and error results carry no percentage of their own. Without
/// this cache the tray falls back to 「--」 a few seconds after an idle
/// mouse parks its radio, even though a percentage was read moments earlier.
#[derive(Debug, Clone, Default)]
pub struct ReadingCache {
    entries: HashMap<String, CachedReading>,
}

impl ReadingCache {
    /// Stores the newest percentage for one device key.
    fn remember(&mut self, key: &str, percent: u8, updated: DateTime<Local>) {
        self.entries
            .insert(key.to_owned(), CachedReading { percent, updated, acquired: Instant::now() });
    }

    /// Returns the cached percentage, when it was read, and how long ago.
    fn recall(&self, key: &str) -> Option<(u8, DateTime<Local>, Duration)> {
        self.entries
            .get(key)
            .map(|entry| (entry.percent, entry.updated, entry.acquired.elapsed()))
    }
}

/// Shared process-local cache of the last successful reading per device.
pub type SharedReadingCache = Arc<Mutex<ReadingCache>>;

/// Renders a cache age as 「8 秒」 or 「3 分钟」.
fn age_text(age: Duration) -> String {
    if age.as_secs() < 60 {
        format!("{} 秒", age.as_secs().max(1))
    } else {
        format!("{} 分钟", (age.as_secs() / 60).max(1))
    }
}

/// Last Windows error reported by any device opened by one reader.
///
/// A [`Reading`] only carries a human-readable message, so the retry decision is
/// made from the OS error code instead. The tracker below records it after every
/// HID call; the reader inspects it once an attempt has failed.
#[derive(Clone, Default)]
struct DeviceError(Arc<AtomicU32>);

impl DeviceError {
    fn clear(&self) {
        self.0.store(0, Ordering::Relaxed);
    }

    fn store(&self, code: u32) {
        self.0.store(code, Ordering::Relaxed);
    }

    fn load(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }
}

/// Forwards HID calls while recording the device's last error code.
struct TrackedDevice {
    inner: Box<dyn HidDevice>,
    error: DeviceError,
}

impl TrackedDevice {
    fn record<T>(&self, result: Result<T>) -> Result<T> {
        self.error.store(self.inner.last_error());
        result
    }
}

impl HidDevice for TrackedDevice {
    fn prepare_input(&mut self) -> Result<()> {
        let result = self.inner.prepare_input();
        self.record(result)
    }
    fn write_interrupt(&mut self, data: &[u8]) -> Result<bool> {
        let result = self.inner.write_interrupt(data);
        self.record(result)
    }
    fn set_feature(&mut self, data: &[u8]) -> Result<bool> {
        let result = self.inner.set_feature(data);
        self.record(result)
    }

    fn get_feature(&mut self, length: Option<usize>, report_id: u8) -> Result<Option<Vec<u8>>> {
        let result = self.inner.get_feature(length, report_id);
        self.record(result)
    }

    fn write_output(&mut self, data: &[u8]) -> Result<bool> {
        let result = self.inner.write_output(data);
        self.record(result)
    }

    fn read_input(&mut self, timeout_ms: u32) -> Result<Option<Vec<u8>>> {
        let result = self.inner.read_input(timeout_ms);
        self.record(result)
    }

    fn last_error(&self) -> u32 {
        self.inner.last_error()
    }
}

/// Whether a failed attempt may succeed when repeated right away.
fn is_transient_error(code: u32) -> bool {
    TRANSIENT_ERRORS.contains(&code)
}

/// Configuration-driven battery reader with a single enumeration per refresh.
pub struct BatteryReader<B> {
    backend: B,
    config: ConfigStore,
    reading_cache: SharedReadingCache,
    debug: bool,
    device_error: DeviceError,
}

impl<B: HidBackend> BatteryReader<B> {
    /// Creates a reader over a backend and configuration store.
    pub fn new(backend: B, config: ConfigStore) -> Self {
        Self {
            backend,
            config,
            reading_cache: Arc::new(Mutex::new(ReadingCache::default())),
            debug: false,
            device_error: DeviceError::default(),
        }
    }

    /// Creates a reader that shares the reading cache with other workers.
    pub fn with_cache(backend: B, config: ConfigStore, cache: SharedReadingCache) -> Self {
        Self { backend, config, reading_cache: cache, debug: false, device_error: DeviceError::default() }
    }

    /// Enables or disables diagnostics on stderr.
    pub fn set_debug(&mut self, debug: bool) {
        self.debug = debug;
    }

    /// Reads selected enabled devices and enumerates at most once.
    pub fn read_all(&mut self, keys: Option<&[String]>) -> Vec<Reading> {
        let profiles = enabled_profiles(self.config.snapshot().profiles());
        let wanted = select_profiles(profiles, keys);
        self.read_profiles(&wanted)
    }

    /// Reads an already loaded profile list, enumerating HID at most once.
    ///
    /// Lets callers that just loaded the configuration reuse that snapshot
    /// instead of hitting the disk once per refresh and once per device.
    pub fn read_profiles(&mut self, profiles: &[DeviceProfile]) -> Vec<Reading> {
        if profiles.is_empty() {
            return Vec::new();
        }
        match self.backend.enumerate() {
            Ok(interfaces) => self.read_profiles_with_interfaces(profiles, &interfaces),
            Err(error) => profiles
                .iter()
                .map(|profile| self.enumeration_error(profile, &error))
                .collect(),
        }
    }

    /// Reads explicit profiles using an existing interface snapshot.
    ///
    /// Every device is queried on its own thread. A sleeping or absent device
    /// spends its whole timeout waiting, so reading 32 of them in sequence could
    /// take half a minute and made the tray look frozen. The result keeps the
    /// order of `profiles`.
    ///
    /// Locks are taken inside the worker threads on purpose: a Windows mutex
    /// must be released by the thread that acquired it, so neither the lock nor
    /// the device handle can be shared.
    pub fn read_profiles_with_interfaces(&mut self, profiles: &[DeviceProfile], interfaces: &[HidInterface]) -> Vec<Reading> {
        if profiles.len() < 2 {
            return profiles
                .iter()
                .map(|profile| self.read_with_retry(profile, interfaces))
                .collect();
        }
        let workers = profiles.iter().map(|_| self.worker()).collect::<Vec<_>>();
        let mut results: Vec<Option<Reading>> = profiles.iter().map(|_| None).collect();
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(profiles.len());
            for (index, (worker, profile)) in workers.into_iter().zip(profiles).enumerate() {
                let task = move || {
                    let mut worker = worker;
                    (index, worker.read_with_retry(profile, interfaces))
                };
                match std::thread::Builder::new().spawn_scoped(scope, task) {
                    Ok(handle) => handles.push(handle),
                    Err(error) => crate::diag_err!("无法启动设备读取线程：{error}"),
                }
            }
            for handle in handles {
                match handle.join() {
                    Ok((index, reading)) => results[index] = Some(reading),
                    Err(_) => crate::diag_warn!("设备读取线程意外退出，稍后串行重试"),
                }
            }
        });
        let mut readings = Vec::with_capacity(profiles.len());
        for (index, profile) in profiles.iter().enumerate() {
            let reading = match results[index].take() {
                Some(reading) => reading,
                None => self.worker().read_with_retry(profile, interfaces),
            };
            readings.push(reading);
        }
        readings
    }

    /// Builds a reader that owns its own backend for one worker thread.
    fn worker(&self) -> Self {
        Self {
            backend: self.backend.duplicate(),
            config: self.config.clone(),
            reading_cache: Arc::clone(&self.reading_cache),
            debug: self.debug,
            device_error: DeviceError::default(),
        }
    }

    /// Opens an interface and records the device's error code on failure.
    fn open_interface(&mut self, interface: &HidInterface, options: OpenOptions) -> Result<Box<dyn HidDevice>> {
        match self.backend.open(interface, options) {
            Ok(device) => Ok(Box::new(TrackedDevice { inner: device, error: self.device_error.clone() })),
            Err(error) => {
                self.device_error.store(error.win32_code().unwrap_or(0));
                Err(error)
            }
        }
    }

    fn enumeration_error(&self, profile: &DeviceProfile, error: &BatteryTrayError) -> Reading {
        let mut reading = Reading::new(profile, None, ReadingStatus::Error, format!("HID 接口枚举失败：{error}"));
        reading.source = "Windows HID".to_owned();
        reading
    }

    /// Reads selected devices using an existing interface snapshot.
    pub fn read_all_with_interfaces(&mut self, keys: Option<&[String]>, interfaces: &[HidInterface]) -> Vec<Reading> {
        let wanted = select_profiles(enabled_profiles(self.config.snapshot().profiles()), keys);
        self.read_profiles_with_interfaces(&wanted, interfaces)
    }

    /// Reads one configured device, including its disabled state.
    pub fn read_device(&mut self, key: &str) -> Option<Reading> {
        let snapshot = self.config.snapshot();
        let profile = snapshot.profiles().iter().find(|item| item.key == key)?;
        if !profile.enabled {
            return Some(Reading::new(profile, None, ReadingStatus::Disabled, "该设备已关闭查询"));
        }
        match self.backend.enumerate() {
            Ok(interfaces) => Some(self.read_with_retry(profile, &interfaces)),
            Err(error) => Some(Reading::new(profile, None, ReadingStatus::Error, format!("HID 接口枚举失败：{error}"))),
        }
    }

    /// Tests an unsaved profile in the device manager.
    pub fn read_profile(&mut self, profile: &DeviceProfile) -> Reading {
        match self.backend.enumerate() {
            Ok(interfaces) => self.read_with_retry(profile, &interfaces),
            Err(error) => Reading::new(profile, None, ReadingStatus::Error, format!("HID 接口枚举失败：{error}")),
        }
    }

    fn read_with_retry(&mut self, profile: &DeviceProfile, interfaces: &[HidInterface]) -> Reading {
        // Prefer the primary transport deterministically when both are present.
        // Never try another PID after a failed write, decode or ambiguous match.
        if profile.alternate_protocol.is_some() && matching_interfaces(profile, interfaces).is_empty() {
            match profile.alternate() {
                Ok(Some(mode)) => {
                    let mut reading = self.read_with_retry(&mode, interfaces);
                    reading.detail.insert("connection_pid".into(), mode.match_.pid.into());
                    return reading;
                }
                Err(error) => return Reading::new(profile, None, ReadingStatus::Error, error),
                Ok(None) => {}
            }
        }
        let planned = match crate::profiles::query_budget(profile)
            .and_then(|ms| crate::profiles::check_response_identity(profile).map(|_| ms))
        {
            Ok(ms) => ms,
            Err(error) => return Reading::new(profile, None, ReadingStatus::Error, error),
        };
        let interface = match select_interface(profile, interfaces) {
            Ok(Some(item)) => item,
            Ok(None) => {
                return self.with_cached_percent(Reading::new(
                    profile,
                    None,
                    ReadingStatus::NotFound,
                    format!("未找到设备 {}，请检查 VID/PID 和连接状态", profile.name),
                ))
            }
            Err(error) => return Reading::new(profile, None, ReadingStatus::Error, error),
        };
        let start = Instant::now();
        let lock_key = interface_lock_key(interface);
        let lock = match self.backend.lock(&lock_key, DEVICE_LOCK_TIMEOUT_MS) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                return self.with_cached_percent(Reading::new(
                    profile,
                    None,
                    ReadingStatus::Busy,
                    "设备正被另一个窗口读取，请稍后重试",
                ))
            }
            Err(error) => {
                return self.with_cached_percent(Reading::new(
                    profile,
                    None,
                    ReadingStatus::Error,
                    format!("获取设备锁失败：{error}"),
                ))
            }
        };
        let _lock = lock;
        self.device_error.clear();
        let mut first = self.dispatch(profile, interface);
        let code = self.record_result_code(&mut first);
        if first.status != ReadingStatus::Error {
            return self.with_cached_percent(first);
        }
        // A configured multi-attempt exchange already owns its retries.
        if crate::profiles::exchange_attempts(profile) > 1
            || !is_transient_error(code)
            || start.elapsed() + Duration::from_millis(planned) > Duration::from_millis(crate::profiles::QUERY_BUDGET_MS)
        {
            if self.debug {
                crate::diag_warn!("[{}] 状态 error（{}，错误码 {code}），不重试", profile.key, first.message);
            }
            return self.with_cached_percent(first);
        }
        if self.debug {
            crate::diag_warn!("[{}] 状态 error（{}，错误码 {code}），重试一次", profile.key, first.message);
        }
        self.device_error.clear();
        let mut retried = self.dispatch(profile, interface);
        if let Some(used) = retried.detail.get_mut("attempts_used") {
            *used = (used.as_u64().unwrap_or(0) + first.detail.get("attempts_used").and_then(Value::as_u64).unwrap_or(0)).into();
        }
        retried.detail.insert("retry_win32_code".into(), code.into());
        self.record_result_code(&mut retried);
        self.with_cached_percent(retried)
    }

    // A fallback Input timeout may follow a more informative Feature error.
    fn record_result_code(&self, reading: &mut Reading) -> u32 {
        let code = reading
            .detail
            .get("win32_code")
            .and_then(Value::as_u64)
            .and_then(|code| u32::try_from(code).ok())
            .unwrap_or_else(|| self.device_error.load());
        if code != 0 && reading.status == ReadingStatus::Error && !reading.detail.contains_key("matched") {
            reading.detail.insert("win32_code".into(), code.into());
            return code;
        }
        0
    }

    /// Remembers a fresh percentage, and fills in the previous one otherwise.
    ///
    /// The number no longer disappears while a 2.4G device parks its radio: the
    /// receiver keeps answering and reports the device as asleep, so the last
    /// reading is shown again with a note saying how old it is. That case is
    /// downgraded from 「离线」 to 「休眠」 as well — an idle device is not a failed
    /// read, and it must not count towards the failure streak noted in the
    /// log.
    fn with_cached_percent(&self, mut reading: Reading) -> Reading {
        let Ok(mut cache) = self.reading_cache.lock() else {
            return reading;
        };
        if matches!(reading.status, ReadingStatus::Ok | ReadingStatus::Charging) {
            if let Some(percent) = reading.percent {
                cache.remember(&reading.key, percent, reading.updated);
            }
            return reading;
        }
        if reading.percent.is_some() {
            return reading;
        }
        let Some((percent, updated, age)) = cache.recall(&reading.key) else {
            return reading;
        };
        reading.percent = Some(percent);
        reading.updated = updated;
        if reading.status == ReadingStatus::Offline {
            reading.status = ReadingStatus::Sleeping;
        }
        let note = format!("显示 {}前的读数", age_text(age));
        reading.message = if reading.message.trim().is_empty() {
            note
        } else {
            format!("{}（{note}）", reading.message.trim())
        };
        reading.detail.insert("cached".to_owned(), Value::from(true));
        reading.detail.insert("age".to_owned(), Value::from(age.as_secs_f64()));
        reading
    }

    fn dispatch(&mut self, profile: &DeviceProfile, interface: &HidInterface) -> Reading {
        match profile.protocol.as_str() {
            "hid_feature" | "hid_output_input" | "hid_event" | "hid_exchange" => self.read_exchange(profile, interface),
            "logitech_hidpp" => self.read_logitech(profile, interface),
            protocol => Reading::new(profile, None, ReadingStatus::Unsupported, format!("不支持的协议：{protocol}")),
        }
    }

    fn read_logitech(&mut self, profile: &DeviceProfile, interface: &HidInterface) -> Reading {
        if profile.match_.vid != 0x046D {
            return Reading::new(profile, None, ReadingStatus::Unsupported, "HID++ 仅支持 Logitech VID 0x046D");
        }
        let mut device = match self.open_interface(interface, OpenOptions { write: true, read: true }) {
            Ok(device) => device,
            Err(error) => return Reading::new(profile, None, ReadingStatus::Error, format!("无法打开 HID++ 接口：{error}")),
        };
        crate::protocols::logitech::read(profile, &mut *device)
    }

    /// Legacy presets and configurable exchanges share the same retry budget.
    fn read_exchange(&mut self, profile: &DeviceProfile, interface: &HidInterface) -> Reading {
        let request = &profile.request;
        let (write_mode, read_mode) = crate::profiles::transfer_modes(profile);
        if !EXCHANGE_WRITE_MODES.contains(&write_mode) || !EXCHANGE_READ_MODES.contains(&read_mode) {
            return Reading::new(profile, None, ReadingStatus::Error, "request.write 或 request.read 无效");
        }
        let payload = match parse_hex(&request.bytes_hex) {
            Ok(payload) => payload,
            Err(error) => return Reading::new(profile, None, ReadingStatus::Error, format!("请求字节无效：{error}")),
        };
        if write_mode == "none" && !payload.is_empty() {
            return Reading::new(profile, None, ReadingStatus::Error, "request.write 为 none 时 bytes_hex 必须留空");
        }
        if write_mode != "none" && payload.is_empty() {
            return Reading::new(profile, None, ReadingStatus::Error, "没有配置请求字节");
        }
        let reads_feature = matches!(read_mode, "feature" | "both");
        let reads_input = matches!(read_mode, "input" | "both");
        let options = OpenOptions { write: write_mode != "none" || reads_feature, read: reads_input };
        let attempts = crate::profiles::exchange_attempts(profile);
        let mut used = 0;
        let mut reusable = None;
        loop {
            if used > 0 && request.interval_ms > 0 {
                std::thread::sleep(Duration::from_millis(u64::from(request.interval_ms)));
            }
            used += 1;
            let mut device = match reusable.take().map_or_else(|| self.open_interface(interface, options), Ok) {
                Ok(device) => device,
                Err(error) => {
                    let mut reading =
                        transfer_error(profile, error.win32_code().unwrap_or(0), format!("无法打开控制接口（{error}）"));
                    reading.detail.insert("attempts_used".into(), used.into());
                    return reading;
                }
            };
            let mut result = Self::exchange_once(profile, interface, &mut *device, &payload);
            result.detail.insert("attempts_used".into(), used.into());
            let code = result.detail.get("win32_code").and_then(Value::as_u64).unwrap_or(0) as u32;
            let retry = match result.status {
                ReadingStatus::Busy => true,
                ReadingStatus::Offline => no_response(&result),
                ReadingStatus::Error => is_transient_error(code) || result.detail.contains_key("matched"),
                _ => false,
            };
            if !retry || used >= attempts {
                return result;
            }
            // Drop a prearmed handle before the next round, even after a failed
            // write. Windows cancels outstanding I/O on Drop. The same interface
            // stays locked and the next attempt cannot consume the old read.
            if !request.input_before_output {
                reusable = Some(device);
            }
        }
    }

    fn exchange_once(profile: &DeviceProfile, interface: &HidInterface, device: &mut dyn HidDevice, payload: &[u8]) -> Reading {
        let (write, read) = crate::profiles::transfer_modes(profile);
        if let Err(message) = begin_exchange(profile, device, payload) {
            return transfer_error(profile, device.last_error(), message);
        }
        if write != "none" {
            std::thread::sleep(Duration::from_millis(u64::from(profile.request.settle_ms)));
        }
        if read == "input" {
            return Self::listen_for_report(profile, device);
        }
        let (id, source) = feature_selector(profile);
        let length = (profile.request.read_len > 0).then_some(usize::from(profile.request.read_len));
        let response = device.get_feature(length, id);
        let code = device.last_error();
        let mut feature = match response {
            Ok(Some(data)) => decode_generic_response(profile, &data),
            Ok(None) if code == 0 => {
                let mut empty = Reading::new(
                    profile,
                    None,
                    ReadingStatus::Offline,
                    format!("没有返回 Feature 响应（read_report_id={id}），请核对接口及声明的 Report ID"),
                );
                empty.detail.insert("failure_reason".into(), "no_response".into());
                empty
            }
            Ok(None) => transfer_error(profile, code, format!("Feature 读取失败（read_report_id={id}，Win32 {code}）")),
            Err(error) => transfer_error(profile, code, format!("Feature 读取失败（read_report_id={id}）：{error}")),
        };
        // A confirmed busy/offline reply belongs to this query. Do not replace it
        // with an older queued Input report.
        if read == "both" && (feature.status == ReadingStatus::Error || no_response(&feature)) {
            let mut input = Self::listen_for_report(profile, device);
            // A silent Input fallback must not erase a concrete Feature failure.
            if !no_response(&input) {
                input.detail.insert("feature_result".into(), feature.detail.into());
                feature = input;
            }
        }
        feature.detail.insert("read_report_id".into(), id.into());
        feature.detail.insert("read_report_id_source".into(), source.into());
        feature
            .detail
            .insert("feature_len".into(), length.unwrap_or(usize::from(interface.feature_len)).into());
        feature
    }

    fn listen_for_report(profile: &DeviceProfile, device: &mut dyn HidDevice) -> Reading {
        let deadline = Instant::now() + Duration::from_millis(u64::from(profile.request.timeout_ms));
        let mut last_invalid = None;
        let mut ignored = 0_u32;
        while Instant::now() < deadline {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .clamp(10, u128::from(u32::MAX)) as u32;
            match device.read_input(remaining) {
                Ok(Some(data)) => {
                    if !response_matches(profile, &data) {
                        ignored += 1;
                        continue;
                    }
                    let mut reading = decode_generic_response(profile, &data);
                    reading.detail.insert("ignored_reports".to_owned(), ignored.into());
                    if matches!(
                        reading.status,
                        ReadingStatus::Ok
                            | ReadingStatus::Charging
                            | ReadingStatus::Sleeping
                            | ReadingStatus::Offline
                            | ReadingStatus::Busy
                    ) {
                        return reading;
                    }
                    last_invalid = Some(reading);
                }
                Ok(None) => {
                    let code = device.last_error();
                    if !matches!(code, 0 | 258 | 1460) {
                        return transfer_error(profile, code, format!("Input 读取失败（Win32 {code}）"));
                    }
                    // Nothing arrived yet: back off instead of polling flat out.
                    std::thread::sleep(Duration::from_millis(u64::from(remaining.min(READ_POLL_BACKOFF_MS))));
                }
                Err(error) => return transfer_error(profile, device.last_error(), format!("Input 读取失败：{error}")),
            }
        }
        let mut reading = last_invalid.unwrap_or_else(|| {
            let mut empty = Reading::new(profile, None, ReadingStatus::Offline, "设备没有返回匹配的电量响应");
            empty.detail.insert("failure_reason".into(), "no_response".into());
            empty
        });
        reading.detail.insert("ignored_reports".to_owned(), ignored.into());
        reading
    }
}

/// Single-collection raw capture and decoded reads use exactly the same send sequence.
pub(crate) fn begin_exchange(
    profile: &DeviceProfile,
    device: &mut dyn HidDevice,
    payload: &[u8],
) -> std::result::Result<(), String> {
    let (write, _) = crate::profiles::transfer_modes(profile);
    if profile.request.input_before_output {
        device.prepare_input().map_err(|error| format!("Input 预监听失败：{error}"))?;
    }
    let (label, sent) = match write {
        "none" => return Ok(()),
        "feature" => ("Feature", device.set_feature(payload)),
        "output" if profile.request.output_method == "interrupt" => ("Output (WriteFile)", device.write_interrupt(payload)),
        "output" if profile.request.output_method == "control" => ("Output", device.write_output(payload)),
        _ => return Err("request.write 或 output_method 无效".into()),
    };
    match sent {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!("{label} 写入失败")),
        Err(error) => Err(format!("{label} 写入失败：{error}")),
    }
}

fn no_response(reading: &Reading) -> bool {
    reading
        .detail
        .get("failure_reason")
        .is_some_and(|reason| reason == "no_response")
}

fn transfer_error(profile: &DeviceProfile, code: u32, message: String) -> Reading {
    let mut failure = Reading::new(profile, None, ReadingStatus::Error, message);
    failure.detail.insert("failure_reason".into(), "transport_error".into());
    if code != 0 {
        failure.detail.insert("win32_code".into(), code.into());
    }
    failure
}

/// GetFeature's selector is independent of the expected returned report ID.
pub(crate) fn feature_selector(profile: &DeviceProfile) -> (u8, &'static str) {
    if let Some(id) = profile.request.read_report_id.and_then(|id| u8::try_from(id).ok()) {
        (id, "request.read_report_id")
    } else if let Ok(id) = u8::try_from(profile.response.report_id) {
        (id, "response.report_id")
    } else {
        (0, "default")
    }
}

fn select_profiles(profiles: Vec<DeviceProfile>, keys: Option<&[String]>) -> Vec<DeviceProfile> {
    match keys {
        None => profiles,
        Some(keys) => {
            let mut selected = Vec::new();
            for key in keys {
                if !selected.contains(key) && profiles.iter().any(|item| &item.key == key) {
                    selected.push(key.clone());
                }
            }
            profiles.into_iter().filter(|item| selected.contains(&item.key)).collect()
        }
    }
}

/// Reports whether the enumeration still contains an interface that matches
/// the profile.
///
/// A 2.4G receiver is a USB device of its own, so unplugging it removes every
/// matching interface even though the profile stays in the config. The tray
/// uses this to hide the icon instead of leaving a dead 「--」 behind.
pub fn has_matching_interface(profile: &DeviceProfile, interfaces: &[HidInterface]) -> bool {
    !matching_interfaces(profile, interfaces).is_empty()
        || profile
            .alternate()
            .ok()
            .flatten()
            .is_some_and(|mode| !matching_interfaces(&mode, interfaces).is_empty())
}

fn matching_interfaces<'a>(profile: &DeviceProfile, interfaces: &'a [HidInterface]) -> Vec<&'a HidInterface> {
    interfaces
        .iter()
        .filter(|item| {
            let rules = &profile.match_;
            (rules.vid == 0 || item.vendor_id == rules.vid)
                && (rules.pid == 0 || item.product_id == rules.pid)
                && rules.usage_page.is_none_or(|value| item.usage_page == value)
                && rules.usage.is_none_or(|value| item.usage == value)
                && (rules.interface_number < 0 || item.interface_number == rules.interface_number)
                && (rules.product_contains.is_empty()
                    || item.product.to_lowercase().contains(&rules.product_contains.to_lowercase()))
                && (rules.input_len == 0 || item.input_len == rules.input_len)
                && (rules.output_len == 0 || item.output_len == rules.output_len)
                && (rules.feature_len == 0 || item.feature_len == rules.feature_len)
        })
        .collect()
}

/// The lock and every attempted transfer use the same resolved collection.
/// Vendor collections come first in diagnostics, never as a silent tie-break.
pub(crate) fn select_interface<'a>(
    p: &DeviceProfile,
    devices: &'a [HidInterface],
) -> std::result::Result<Option<&'a HidInterface>, String> {
    let mut candidates = matching_interfaces(p, devices);
    if candidates.is_empty() {
        return Ok(None);
    }
    let size = parse_hex(&p.request.bytes_hex)
        .map_err(|e| format!("请求字节无效：{e}"))?
        .len();
    let (write, read) = crate::profiles::transfer_modes(p);
    let offset = crate::profiles::last_response_offset(p);
    candidates.retain(|item| {
        if p.protocol == "logitech_hidpp" {
            return item.usage_page >= 0xff00 && item.input_len >= 7 && item.output_len >= 7;
        }
        let send = match write {
            "none" => true,
            "output" => item.output_len > 0 && usize::from(item.output_len) >= size,
            "feature" => item.feature_len > 0 && usize::from(item.feature_len) >= size,
            _ => false,
        };
        let input = item.input_len > 0 && i32::from(item.input_len) > offset;
        let feature = item.feature_len > 0 && item.feature_len >= p.request.read_len && i32::from(item.feature_len) > offset;
        send && match read {
            "feature" => feature,
            "input" => input,
            "both" => input && feature,
            _ => false,
        }
    });
    match candidates.as_slice() {
        [item] => Ok(Some(*item)),
        [] => Err(format!("没有支持 {write} → {read} 及所需报文长度的接口，请检查 MI、Usage 和包长")),
        _ => {
            candidates.sort_by_key(|i| (i.usage_page < 0xff00, i.interface_number, i.usage_page, i.usage));
            let choices = candidates
                .iter()
                .map(|i| {
                    format!(
                        "MI={} {:04X}:{:04X} I/O/F={}/{}/{}",
                        i.interface_number, i.usage_page, i.usage, i.input_len, i.output_len, i.feature_len
                    )
                })
                .collect::<Vec<_>>()
                .join("；");
            let hint = if p.protocol == "logitech_hidpp" {
                "。请核对声明的 Report ID，当前 HID++ 请求需要 Output 0x10（7B），响应可为 Input 0x10（7B）或 0x11（20B）"
            } else {
                ""
            };
            Err(format!("多个可用接口，请指定 usage_page、usage 或包长：{choices}{hint}"))
        }
    }
}

/// All agent and tray operations on a collection share this lock key.
pub(crate) fn interface_lock_key(interface: &HidInterface) -> String {
    let digest = Sha256::digest(interface.path.to_lowercase().as_bytes());
    let short = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    format!("if-{short}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::sample_profiles;

    #[derive(Default)]
    struct EmptyBackend {
        enumerations: usize,
    }

    struct EmptyLock;
    impl HidLock for EmptyLock {}

    impl HidBackend for EmptyBackend {
        fn enumerate(&mut self) -> Result<Vec<HidInterface>> {
            self.enumerations += 1;
            Ok(Vec::new())
        }

        fn open(&mut self, _interface: &HidInterface, _options: OpenOptions) -> Result<Box<dyn HidDevice>> {
            Err(crate::error::BatteryTrayError::Hid("no device".to_owned()))
        }

        fn lock(&mut self, _key: &str, _timeout_ms: u32) -> Result<Option<Box<dyn HidLock>>> {
            Ok(Some(Box::new(EmptyLock)))
        }

        fn duplicate(&self) -> Self {
            Self::default()
        }
    }

    struct ResponseDevice {
        response: Option<Vec<u8>>,
    }

    impl HidDevice for ResponseDevice {
        fn set_feature(&mut self, _data: &[u8]) -> Result<bool> {
            Ok(true)
        }

        fn get_feature(&mut self, _length: Option<usize>, _report_id: u8) -> Result<Option<Vec<u8>>> {
            Ok(self.response.clone())
        }

        fn write_output(&mut self, _data: &[u8]) -> Result<bool> {
            Ok(false)
        }

        fn read_input(&mut self, _timeout_ms: u32) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }
    }

    struct ResponseBackend {
        response: Option<Vec<u8>>,
    }

    impl HidBackend for ResponseBackend {
        fn enumerate(&mut self) -> Result<Vec<HidInterface>> {
            Ok(vec![test_interface()])
        }

        fn open(&mut self, _interface: &HidInterface, _options: OpenOptions) -> Result<Box<dyn HidDevice>> {
            Ok(Box::new(ResponseDevice { response: self.response.clone() }))
        }

        fn lock(&mut self, _key: &str, _timeout_ms: u32) -> Result<Option<Box<dyn HidLock>>> {
            Ok(Some(Box::new(EmptyLock)))
        }

        fn duplicate(&self) -> Self {
            Self { response: self.response.clone() }
        }
    }

    /// Feature and write operations fail with a fixed code. Input times out.
    struct FailingDevice {
        error: u32,
    }

    impl HidDevice for FailingDevice {
        fn set_feature(&mut self, _data: &[u8]) -> Result<bool> {
            Ok(false)
        }

        fn get_feature(&mut self, _length: Option<usize>, _report_id: u8) -> Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn write_output(&mut self, _data: &[u8]) -> Result<bool> {
            Ok(false)
        }

        fn read_input(&mut self, _timeout_ms: u32) -> Result<Option<Vec<u8>>> {
            self.error = 258;
            Ok(None)
        }

        fn last_error(&self) -> u32 {
            self.error
        }
    }

    struct FailingBackend {
        error: u32,
        opens: Arc<AtomicU32>,
    }

    impl HidBackend for FailingBackend {
        fn enumerate(&mut self) -> Result<Vec<HidInterface>> {
            Ok(vec![test_interface()])
        }

        fn open(&mut self, _interface: &HidInterface, _options: OpenOptions) -> Result<Box<dyn HidDevice>> {
            self.opens.fetch_add(1, Ordering::Relaxed);
            Ok(Box::new(FailingDevice { error: self.error }))
        }

        fn lock(&mut self, _key: &str, _timeout_ms: u32) -> Result<Option<Box<dyn HidLock>>> {
            Ok(Some(Box::new(EmptyLock)))
        }

        fn duplicate(&self) -> Self {
            Self { error: self.error, opens: Arc::clone(&self.opens) }
        }
    }

    fn test_interface() -> HidInterface {
        HidInterface {
            path: "mouse".to_owned(),
            vendor_id: 0x1234,
            product_id: 0x5678,
            product: "Test Mouse".to_owned(),
            manufacturer: String::new(),
            serial: String::new(),
            usage_page: 0xFFFF,
            usage: 0x0002,
            input_len: 65,
            output_len: 65,
            feature_len: 65,
            interface_number: 2,
        }
    }

    #[test]
    fn retry_only_repeats_transient_errors() {
        let Some(profile) = sample_profiles().into_iter().next() else {
            return;
        };
        let temporary = crate::test_support::temp_dir();
        assert!(temporary.is_ok());
        let Some(store) = temporary.ok().map(|dir| ConfigStore::new(dir.path().join("BatteryTray"))) else {
            return;
        };
        // 1 is ERROR_INVALID_FUNCTION: repeating it cannot help. 258 means the
        // driver still owned the read, so a second attempt is worthwhile.
        for (error, expected) in [(1_u32, 1_u32), (258, 2)] {
            let opens = Arc::new(AtomicU32::new(0));
            let backend = FailingBackend { error, opens: Arc::clone(&opens) };
            let mut reader = BatteryReader::new(backend, store.clone());
            let reading = reader.read_profile(&profile);
            assert_eq!(reading.status, ReadingStatus::Error);
            assert_eq!(opens.load(Ordering::Relaxed), expected, "error code {error} must open the device {expected} time(s)");
        }
    }

    #[test]
    fn parallel_reads_keep_the_configured_order() {
        let temporary = crate::test_support::temp_dir();
        assert!(temporary.is_ok());
        let Some(store) = temporary.ok().map(|dir| ConfigStore::new(dir.path().join("BatteryTray"))) else {
            return;
        };
        let profiles = sample_profiles();
        assert!(profiles.len() >= 2);
        let mut reader = BatteryReader::new(EmptyBackend::default(), store);
        let readings = reader.read_profiles_with_interfaces(&profiles, &[]);
        let keys = readings.iter().map(|reading| reading.key.clone()).collect::<Vec<_>>();
        let expected = profiles.iter().map(|profile| profile.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys, expected);
        assert!(readings.iter().all(|reading| reading.status == ReadingStatus::NotFound));
    }

    #[test]
    fn interface_lock_key_identifies_hardware_not_profile_key() {
        let mut item = test_interface();
        let key = interface_lock_key(&item);
        item.path.make_ascii_uppercase();
        assert_eq!(key, interface_lock_key(&item));
        item.path.push('2');
        assert_ne!(key, interface_lock_key(&item));
    }

    #[test]
    fn mouse_sleep_cache_persists_across_reader_workers() {
        let temporary = crate::test_support::temp_dir();
        assert!(temporary.is_ok());
        let Some(directory) = temporary.ok() else {
            return;
        };
        let store = ConfigStore::new(directory.path().join("BatteryTray"));
        let Some(profile) = sample_profiles().into_iter().next() else {
            return;
        };
        let mut response = vec![0_u8; 65];
        response[0] = 0;
        response[1] = 1;
        response[3] = 81;
        response[5] = 0;
        response[7] = 2;
        let cache = SharedReadingCache::default();
        let mut fresh_reader =
            BatteryReader::with_cache(ResponseBackend { response: Some(response) }, store.clone(), Arc::clone(&cache));
        let fresh = fresh_reader.read_profile(&profile);
        assert_eq!(fresh.percent, Some(81));
        let acquired_at = fresh.updated;
        // An offline reply is not a fresh battery sample. Keep the previously
        // verified value and its acquisition time, not bytes from this packet.
        let mut idle = vec![0_u8; 65];
        idle[1] = 1;
        idle[3] = 66;
        idle[5] = 1;
        let mut sleeping_reader =
            BatteryReader::with_cache(ResponseBackend { response: Some(idle) }, store.clone(), Arc::clone(&cache));
        let sleeping = sleeping_reader.read_profile(&profile);
        assert_eq!(sleeping.percent, Some(81));
        assert_eq!(sleeping.status, ReadingStatus::Sleeping);
        assert!(sleeping.detail.contains_key("cached"));
        assert_eq!(sleeping.updated, acquired_at);

        // Silence after that point falls back to the last level, annotated.
        let mut silent_reader = BatteryReader::with_cache(ResponseBackend { response: None }, store, cache);
        let silent = silent_reader.read_profile(&profile);
        assert_eq!(silent.percent, Some(81));
        assert_eq!(silent.status, ReadingStatus::Sleeping);
        assert_eq!(silent.updated, acquired_at);
        assert_eq!(silent.detail["failure_reason"], "no_response");
        assert!(silent.detail.contains_key("cached"));
    }

    #[test]
    fn shared_enumeration_and_key_filtering() {
        let temporary = crate::test_support::temp_dir();
        assert!(temporary.is_ok());
        let Some(store) = temporary.ok().map(|dir| ConfigStore::new(dir.path().join("BatteryTray"))) else {
            return;
        };
        assert!(crate::profiles::save_profiles(&store, &sample_profiles()).is_ok());
        let mut reader = BatteryReader::new(EmptyBackend::default(), store);
        let readings = reader.read_all(None);
        assert_eq!(readings.len(), 2);
        assert!(readings.iter().all(|item| item.status == ReadingStatus::NotFound));
        assert_eq!(reader.backend.enumerations, 1);
        let selected = reader.read_all(Some(&["mouse".to_owned(), "unknown".to_owned()]));
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].key, "mouse");
        assert_eq!(reader.backend.enumerations, 2);
        assert!(reader.read_all(Some(&[])).is_empty());
        assert_eq!(reader.backend.enumerations, 2);
    }

    #[derive(Default)]
    struct ScriptedState {
        opens: Vec<(bool, bool)>,
        outputs: Vec<Vec<u8>>,
        inputs: std::collections::VecDeque<Option<Vec<u8>>>,
        feature_writes: Vec<Vec<u8>>,
        feature_reads: Vec<(Option<usize>, u8)>,
        feature_responses: std::collections::VecDeque<Option<Vec<u8>>>,
    }

    struct ScriptedBackend {
        state: Arc<Mutex<ScriptedState>>,
    }

    impl ScriptedBackend {
        fn new(inputs: impl IntoIterator<Item = Option<Vec<u8>>>) -> Self {
            Self::with_features([], inputs)
        }

        fn with_features(
            features: impl IntoIterator<Item = Option<Vec<u8>>>,
            inputs: impl IntoIterator<Item = Option<Vec<u8>>>,
        ) -> Self {
            let mut queue = std::collections::VecDeque::new();
            queue.extend(inputs);
            let mut feature_queue = std::collections::VecDeque::new();
            feature_queue.extend(features);
            Self {
                state: Arc::new(Mutex::new(ScriptedState {
                    opens: Vec::new(),
                    outputs: Vec::new(),
                    inputs: queue,
                    feature_writes: Vec::new(),
                    feature_reads: Vec::new(),
                    feature_responses: feature_queue,
                })),
            }
        }
    }

    struct ScriptedDevice {
        state: Arc<Mutex<ScriptedState>>,
    }

    impl HidDevice for ScriptedDevice {
        fn set_feature(&mut self, data: &[u8]) -> Result<bool> {
            let Ok(mut state) = self.state.lock() else {
                return Err(BatteryTrayError::Hid("script lock poisoned".to_owned()));
            };
            state.feature_writes.push(data.to_vec());
            Ok(true)
        }

        fn get_feature(&mut self, length: Option<usize>, report_id: u8) -> Result<Option<Vec<u8>>> {
            let Ok(mut state) = self.state.lock() else {
                return Err(BatteryTrayError::Hid("script lock poisoned".to_owned()));
            };
            state.feature_reads.push((length, report_id));
            Ok(state.feature_responses.pop_front().flatten())
        }

        fn write_output(&mut self, data: &[u8]) -> Result<bool> {
            let Ok(mut state) = self.state.lock() else {
                return Ok(false);
            };
            state.outputs.push(data.to_vec());
            Ok(true)
        }

        fn read_input(&mut self, _timeout_ms: u32) -> Result<Option<Vec<u8>>> {
            let Ok(mut state) = self.state.lock() else {
                return Err(BatteryTrayError::Hid("script lock poisoned".to_owned()));
            };
            Ok(state.inputs.pop_front().flatten())
        }
    }

    impl HidBackend for ScriptedBackend {
        fn enumerate(&mut self) -> Result<Vec<HidInterface>> {
            Ok(vec![test_interface()])
        }

        fn open(&mut self, _interface: &HidInterface, options: OpenOptions) -> Result<Box<dyn HidDevice>> {
            let Ok(mut state) = self.state.lock() else {
                return Err(BatteryTrayError::Hid("script lock poisoned".to_owned()));
            };
            state.opens.push((options.write, options.read));
            drop(state);
            Ok(Box::new(ScriptedDevice { state: Arc::clone(&self.state) }))
        }

        fn lock(&mut self, _key: &str, _timeout_ms: u32) -> Result<Option<Box<dyn HidLock>>> {
            Ok(Some(Box::new(EmptyLock)))
        }

        fn duplicate(&self) -> Self {
            Self { state: Arc::clone(&self.state) }
        }
    }

    #[test]
    fn interrupt_query_arms_input_before_output_and_filters_identity() {
        struct Ordered {
            calls: Vec<&'static str>,
            reports: std::collections::VecDeque<Vec<u8>>,
        }
        impl HidDevice for Ordered {
            fn prepare_input(&mut self) -> Result<()> {
                self.calls.push("arm");
                Ok(())
            }
            fn write_interrupt(&mut self, _: &[u8]) -> Result<bool> {
                self.calls.push("interrupt");
                Ok(true)
            }
            fn write_output(&mut self, _: &[u8]) -> Result<bool> {
                unreachable!()
            }
            fn set_feature(&mut self, _: &[u8]) -> Result<bool> {
                unreachable!()
            }
            fn get_feature(&mut self, _: Option<usize>, _: u8) -> Result<Option<Vec<u8>>> {
                unreachable!()
            }
            fn read_input(&mut self, _: u32) -> Result<Option<Vec<u8>>> {
                self.calls.push("read");
                Ok(self.reports.pop_front())
            }
        }
        let mut profile = event_test_profile();
        profile.protocol = "hid_exchange".into();
        profile.request.write = "output".into();
        profile.request.read = "input".into();
        profile.request.output_method = "interrupt".into();
        profile.request.input_before_output = true;
        profile.request.bytes_hex = "00 30".into();
        profile.response.report_id = 0;
        let mut device = Ordered { calls: vec![], reports: [vec![1, 0, 0, 99, 0, 0], vec![0, 0, 0, 73, 0, 0]].into() };
        let result = BatteryReader::<ScriptedBackend>::exchange_once(&profile, &test_interface(), &mut device, &[0, 48]);
        assert_eq!(result.percent, Some(73));
        assert_eq!(device.calls, ["arm", "interrupt", "read", "read"]);
    }

    fn event_test_profile() -> DeviceProfile {
        let Some(mut profile) = sample_profiles().into_iter().next() else {
            unreachable!()
        };
        profile.protocol = "hid_event".to_owned();
        profile.request.bytes_hex.clear();
        profile.request.settle_ms = 0;
        profile.request.timeout_ms = 250;
        profile
    }

    #[test]
    fn hid_event_listens_read_only_and_filters_report_ids() {
        let profile = event_test_profile();
        let backend = ScriptedBackend::new([Some(vec![1, 0, 0, 99, 0, 0]), Some(vec![0, 0, 0, 73, 0, 0])]);
        let state = Arc::clone(&backend.state);
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let reading = reader.dispatch(&profile, &test_interface());
        assert_eq!(reading.status, ReadingStatus::Ok);
        assert_eq!(reading.percent, Some(73));
        let Ok(recorded) = state.lock() else {
            return;
        };
        assert_eq!(recorded.opens, vec![(false, true)]);
        assert!(recorded.outputs.is_empty());
    }

    #[test]
    fn hid_event_handshake_and_output_input_share_report_loop() {
        let mut event = event_test_profile();
        event.request.bytes_hex = "03 12 07".to_owned();
        let backend = ScriptedBackend::new([Some(vec![0, 0, 0, 64, 0, 0])]);
        let state = Arc::clone(&backend.state);
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let reading = reader.dispatch(&event, &test_interface());
        assert_eq!(reading.status, ReadingStatus::Ok);
        assert_eq!(reading.percent, Some(64));
        let Ok(recorded) = state.lock() else {
            return;
        };
        assert_eq!(recorded.opens, vec![(true, true)]);
        assert_eq!(recorded.outputs, vec![vec![0x03, 0x12, 0x07]]);
        drop(recorded);

        let mut output_input = event_test_profile();
        output_input.protocol = "hid_output_input".to_owned();
        output_input.request.bytes_hex = "03 12 07".to_owned();
        let backend = ScriptedBackend::new([Some(vec![0, 0, 0, 55, 0, 0])]);
        let state = Arc::clone(&backend.state);
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let reading = reader.dispatch(&output_input, &test_interface());
        assert_eq!(reading.status, ReadingStatus::Ok);
        assert_eq!(reading.percent, Some(55));
        let Ok(recorded) = state.lock() else {
            return;
        };
        assert_eq!(recorded.opens, vec![(true, true)]);
        assert_eq!(recorded.outputs, vec![vec![0x03, 0x12, 0x07]]);
    }

    #[test]
    fn hid_event_rejects_an_invalid_handshake_without_opening() {
        let mut profile = event_test_profile();
        profile.request.bytes_hex = "0G".to_owned();
        let backend = ScriptedBackend::new([]);
        let state = Arc::clone(&backend.state);
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let reading = reader.dispatch(&profile, &test_interface());
        assert_eq!(reading.status, ReadingStatus::Error);
        assert!(reading.message.contains("请求字节无效"));
        let Ok(recorded) = state.lock() else {
            return;
        };
        assert!(recorded.opens.is_empty());
    }

    fn exchange_test_profile() -> DeviceProfile {
        let mut profile = event_test_profile();
        profile.protocol = "hid_exchange".to_owned();
        profile.request.write = "none".to_owned();
        profile.request.read = "feature".to_owned();
        profile.request.read_len = 6;
        profile
    }

    #[test]
    fn hid_exchange_read_only_feature_never_writes_a_report() {
        let profile = exchange_test_profile();
        let backend = ScriptedBackend::with_features([Some(vec![0, 0, 0, 77, 0, 0])], []);
        let state = Arc::clone(&backend.state);
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let reading = reader.dispatch(&profile, &test_interface());
        assert_eq!(reading.status, ReadingStatus::Ok);
        assert_eq!(reading.percent, Some(77));
        let Ok(recorded) = state.lock() else {
            return;
        };
        // A Feature read needs a read/write handle on Windows, but neither a
        // Feature write nor an Output write may be issued.
        assert_eq!(recorded.opens, vec![(true, false)]);
        assert!(recorded.feature_writes.is_empty());
        assert!(recorded.outputs.is_empty());
        assert_eq!(recorded.feature_reads, vec![(Some(6), 0)]);
    }

    #[test]
    fn feature_status_query_is_sent_again_for_each_new_reader() {
        let mut profile = exchange_test_profile();
        profile.request.read_len = 8;
        profile.response.match_bytes = vec![crate::profiles::ResponseByteMatch { offset: 7, mask: 255, value: 2 }];
        let backend = ScriptedBackend::with_features(
            [
                Some(vec![0; 8]),
                Some(vec![0, 0, 0, 60, 1, 0, 1, 2]),
                Some(vec![0, 0, 0, 59, 1, 0, 1, 2]),
            ],
            [],
        );
        let state = Arc::clone(&backend.state);
        let mut passive = BatteryReader::new(backend.duplicate(), ConfigStore::new(std::env::temp_dir()));
        assert_eq!(passive.dispatch(&profile, &test_interface()).percent, None);
        profile.request.write = "feature".into();
        profile.request.bytes_hex = "00 F7".into();
        for percent in [60, 59] {
            let mut fresh = BatteryReader::new(backend.duplicate(), ConfigStore::new(std::env::temp_dir()));
            let reading = fresh.dispatch(&profile, &test_interface());
            assert_eq!(reading.status, ReadingStatus::Ok);
            assert_eq!(reading.percent, Some(percent));
        }
        let recorded = state.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(recorded.feature_writes, vec![vec![0, 247], vec![0, 247]]);
        assert!(recorded.outputs.is_empty());
    }

    #[test]
    fn hid_exchange_output_then_feature_retries_without_guessing() {
        let mut profile = exchange_test_profile();
        profile.request.write = "output".to_owned();
        profile.request.bytes_hex = "03 12 07".to_owned();
        profile.request.attempts = 2;
        let backend = ScriptedBackend::with_features([None, Some(vec![0, 0, 0, 72, 0, 0])], []);
        let state = Arc::clone(&backend.state);
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let reading = reader.dispatch(&profile, &test_interface());
        assert_eq!(reading.status, ReadingStatus::Ok);
        assert_eq!(reading.percent, Some(72));
        let Ok(recorded) = state.lock() else {
            return;
        };
        assert_eq!(recorded.opens, vec![(true, false)]);
        assert!(recorded.feature_writes.is_empty());
        assert_eq!(recorded.outputs, vec![vec![0x03, 0x12, 0x07], vec![0x03, 0x12, 0x07]]);
        assert_eq!(recorded.feature_reads.len(), 2);
    }

    #[test]
    fn hid_exchange_read_both_falls_back_to_input() {
        let mut profile = exchange_test_profile();
        profile.request.read = "both".to_owned();
        let backend = ScriptedBackend::with_features([None], [Some(vec![0, 0, 0, 66, 0, 0])]);
        let state = Arc::clone(&backend.state);
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let reading = reader.dispatch(&profile, &test_interface());
        assert_eq!(reading.status, ReadingStatus::Ok);
        assert_eq!(reading.percent, Some(66));
        let Ok(recorded) = state.lock() else {
            return;
        };
        assert_eq!(recorded.opens, vec![(true, true)]);
        assert!(recorded.feature_writes.is_empty());
        assert!(recorded.outputs.is_empty());
        assert_eq!(recorded.feature_reads.len(), 1);
    }

    #[test]
    fn feature_selector_and_response_identity_are_independent() {
        let mut profile = exchange_test_profile();
        profile.request.read_report_id = Some(4);
        profile.response.report_id = 3;
        profile.request.attempts = 2;
        let backend = ScriptedBackend::with_features([Some(vec![4, 0, 0, 99, 0, 0]), Some(vec![3, 0, 0, 72, 0, 0])], []);
        let state = Arc::clone(&backend.state);
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        assert_eq!(reader.dispatch(&profile, &test_interface()).percent, Some(72));
        let recorded = state.lock().ok();
        assert_eq!(recorded.as_ref().map(|s| s.feature_reads.clone()), Some(vec![(Some(6), 4), (Some(6), 4)]));
    }

    #[test]
    fn input_ignores_same_report_id_with_wrong_command_and_invalid_flags() {
        let mut profile = event_test_profile();
        profile.response.match_bytes = vec![crate::profiles::ResponseByteMatch { offset: 1, mask: 255, value: 18 }];
        profile.response.valid_offset = 2;
        profile.response.valid_equals = 1;
        let backend = ScriptedBackend::new([
            Some(vec![0, 19, 1, 99, 0, 0]),
            Some(vec![0, 18, 0, 88, 0, 0]),
            Some(vec![0, 18, 1, 73, 0, 0]),
        ]);
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        assert_eq!(reader.dispatch(&profile, &test_interface()).percent, Some(73));
        let invalid = decode_generic_response(&profile, &[0, 18, 0, 88, 0, 0]);
        assert_eq!(invalid.percent, None);
        assert_eq!(invalid.status, ReadingStatus::Error);
    }

    fn p713() -> (DeviceProfile, Vec<HidInterface>) {
        let mut p = crate::profiles::custom_profile("p713", "P713", 1);
        p.protocol = "hid_output_input".into();
        p.match_.vid = 0x0b05;
        p.match_.pid = 0x1a94;
        p.match_.interface_number = 1;
        p.request.bytes_hex = format!("00 12 07{}", " 00".repeat(62));
        p.request.timeout_ms = 50;
        p.request.settle_ms = 0;
        p.response.battery_offset = 5;
        p.response.report_id = 0;
        p.response.valid_offset = 1;
        p.response.valid_equals = 18;
        p.response.charging_offset = 10;
        p.response.charging_mask = 255;
        p.response.charging_equals = 1;
        p.response.match_bytes = [(1, 18), (2, 7)]
            .into_iter()
            .map(|(offset, value)| crate::profiles::ResponseByteMatch { offset, mask: 255, value })
            .collect();
        let items = [
            ("mouse", 0, 1, 2, 9, 0),
            ("keyboard", 1, 1, 6, 9, 2),
            ("consumer", 1, 12, 1, 5, 0),
            ("vendor", 1, 0xff01, 1, 65, 65),
        ]
        .into_iter()
        .map(|(path, interface_number, usage_page, usage, input_len, output_len)| HidInterface {
            path: path.to_owned(),
            vendor_id: p.match_.vid,
            product_id: p.match_.pid,
            interface_number,
            usage_page,
            usage,
            input_len,
            output_len,
            feature_len: 0,
            ..test_interface()
        })
        .collect();
        (p, items)
    }

    fn frame(cmd: u8, percent: u8, charging: u8) -> Vec<u8> {
        let mut v = vec![0; 65];
        v[1] = 0x12;
        v[2] = cmd;
        v[3] = u8::from(cmd == 8);
        v[5] = percent;
        v[6] = 1 - charging; // sleep mode is independent of the charging flag
        v[10] = charging;
        v
    }

    #[test]
    fn mi_ambiguous_never_opens_first_collection() -> std::result::Result<(), String> {
        let (mut p, mut items) = p713();
        for _ in 0..4 {
            assert_eq!(select_interface(&p, &items)?.map(|i| i.path.as_str()), Some("vendor"));
            items.rotate_left(1);
        }
        let mut other = items[3].clone();
        other.path = "other".into();
        other.usage_page = 0xff02;
        items.push(other);
        let backend = ScriptedBackend::new([]);
        let state = backend.state.clone();
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let r = reader.read_with_retry(&p, &items);
        assert_eq!(r.status, ReadingStatus::Error);
        assert!(r.message.contains("FF01") && r.message.contains("FF02"));
        assert!(state.lock().map_err(|_| "poisoned")?.opens.is_empty());
        p.match_.usage_page = Some(0xff02);
        assert_eq!(select_interface(&p, &items)?.map(|i| i.path.as_str()), Some("other"));
        Ok(())
    }

    #[test]
    fn noisy_then_75_and_sleep_never_cache_notification() {
        let (mut p, items) = p713();
        let mut rid = frame(7, 3, 0);
        rid[0] = 1;
        let backend = ScriptedBackend::new([Some(frame(8, 2, 0)), Some(frame(7, 200, 0)), Some(rid), Some(frame(7, 75, 0))]);
        let state = backend.state.clone();
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let rules = std::mem::take(&mut p.response.match_bytes);
        let refused = reader.read_with_retry(&p, &items);
        assert_eq!(refused.percent, None);
        assert!(refused.message.contains("match_bytes"));
        assert!(state.lock().is_ok_and(|s| s.opens.is_empty()));
        p.response.match_bytes = rules;
        let r = reader.read_with_retry(&p, &items);
        assert_eq!((r.status, r.percent), (ReadingStatus::Ok, Some(75)));
        let cached = reader.read_with_retry(&p, &items);
        assert_eq!((cached.status, cached.percent), (ReadingStatus::Sleeping, Some(75)));
        assert_eq!(cached.detail.get("cached"), Some(&Value::Bool(true)));
    }

    fn razer_fixture(attempts: u8) -> DeviceProfile {
        use crate::profiles::ResponseByteMatch;
        let mut p = sample_profiles().remove(0);
        p.match_.vid = 0x1532;
        p.request.attempts = attempts;
        p.request.settle_ms = 0;
        p.request.read_len = 91;
        p.response.match_bytes = vec![ResponseByteMatch { offset: 2, mask: 255, value: 7 }];
        p.response.busy_bytes = vec![ResponseByteMatch { offset: 1, mask: 255, value: 1 }];
        p.response.offline_bytes = vec![ResponseByteMatch { offset: 1, mask: 255, value: 3 }];
        p.response.valid_offset = 1;
        p.response.valid_equals = 2;
        p.response.battery_scale = 100.0 / 255.0;
        p.response.battery_round = "floor".into();
        p
    }

    fn razer_report(status: u8) -> Vec<u8> {
        let mut report = vec![0; 91];
        report[1] = status;
        report[2] = 7;
        report[3] = 193;
        report
    }

    #[test]
    fn feature_retries_busy_then_decodes_floor_and_stops() {
        for protocol in ["hid_feature", "hid_exchange"] {
            let mut p = razer_fixture(3);
            p.protocol = protocol.into();
            p.request.write = "feature".into();
            p.request.read = "feature".into();
            let interface = HidInterface { vendor_id: 0x1532, feature_len: 91, ..test_interface() };
            let backend = ScriptedBackend::with_features([Some(vec![0, 1, 7]), Some(razer_report(2))], []);
            let state = backend.state.clone();
            let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
            let r = reader.read_with_retry(&p, &[interface]);
            assert_eq!((r.status, r.percent), (ReadingStatus::Ok, Some(75)));
            assert_eq!(r.detail["attempts_used"], 2);
            assert_eq!(r.detail["feature_len"], 91);
            let history = state.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(history.feature_reads, vec![(Some(91), 0); 2]);
            assert_eq!(history.feature_writes, vec![vec![0, 247]; 2]);
            assert_eq!(history.opens, vec![(true, false)]);
        }
    }

    #[test]
    fn busy_offline_noise_and_unknown_status_do_not_refresh_cache() {
        let p = razer_fixture(2);
        let interfaces = [HidInterface { vendor_id: 0x1532, feature_len: 91, ..test_interface() }];
        let mut wrong = razer_report(3);
        wrong[2] = 8;
        let backend = ScriptedBackend::with_features(
            [
                Some(razer_report(3)),
                Some(razer_report(2)),
                Some(razer_report(1)),
                Some(razer_report(1)),
                Some(wrong.clone()),
                Some(wrong),
                Some(razer_report(9)),
                Some(razer_report(9)),
                Some(vec![0, 3, 7]),
                None,
                None,
            ],
            [],
        );
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let cold = reader.read_with_retry(&p, &interfaces);
        assert_eq!((cold.status, cold.percent), (ReadingStatus::Offline, None));
        assert_eq!(cold.detail["attempts_used"], 1);
        let fresh = reader.read_with_retry(&p, &interfaces);
        assert_eq!(fresh.percent, Some(75));
        for (status, used) in [
            (ReadingStatus::Busy, 2),
            (ReadingStatus::Error, 2),
            (ReadingStatus::Error, 2),
            (ReadingStatus::Sleeping, 1),
            (ReadingStatus::Sleeping, 2),
        ] {
            let r = reader.read_with_retry(&p, &interfaces);
            assert_eq!(r.status, status);
            assert_eq!(r.detail["attempts_used"], used);
            assert_eq!(r.percent, Some(75));
            assert_eq!(r.updated, fresh.updated);
            assert_eq!(r.detail["cached"], true);
        }
    }

    #[test]
    fn output_input_retries_a_matched_busy_reply_and_ignores_notifications() {
        let (mut p, interfaces) = p713();
        p.request.attempts = 2;
        p.response.busy_bytes = vec![crate::profiles::ResponseByteMatch { offset: 4, mask: 1, value: 1 }];
        let mut busy = frame(7, 2, 0);
        busy[4] = 1;
        let backend = ScriptedBackend::new([Some(frame(8, 2, 0)), Some(busy), Some(frame(7, 82, 1))]);
        let state = backend.state.clone();
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let r = reader.read_with_retry(&p, &interfaces);
        assert_eq!((r.status, r.percent), (ReadingStatus::Charging, Some(82)));
        assert_eq!(r.detail["attempts_used"], 2);
        assert_eq!(state.lock().unwrap_or_else(|e| e.into_inner()).outputs.len(), 2);
    }

    #[test]
    fn both_does_not_replace_confirmed_offline_with_a_queued_percent() {
        let mut p = razer_fixture(2);
        p.protocol = "hid_exchange".into();
        p.request.write = "feature".into();
        p.request.read = "both".into();
        p.match_.input_len = 91;
        let interfaces = [HidInterface { vendor_id: 0x1532, feature_len: 91, input_len: 91, ..test_interface() }];
        let backend = ScriptedBackend::with_features([Some(razer_report(3))], [Some(razer_report(2))]);
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let r = reader.read_with_retry(&p, &interfaces);
        assert_eq!((r.status, r.percent), (ReadingStatus::Offline, None));
        assert_eq!(r.detail["attempts_used"], 1);
    }

    #[test]
    fn both_preserves_win32_error_when_input_is_silent() {
        let mut p = exchange_test_profile();
        p.request.read = "both".into();
        p.request.timeout_ms = 50;
        let backend = FailingBackend { error: 5, opens: Arc::default() };
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let r = reader.read_profile(&p);
        assert_eq!(r.status, ReadingStatus::Error);
        assert_eq!(r.detail["win32_code"], 5);
    }

    #[test]
    fn steelseries_selector_is_explicit_including_default_zero() {
        let mut p = exchange_test_profile();
        p.match_.vid = 0x1038;
        let interfaces = [HidInterface { vendor_id: 0x1038, ..test_interface() }];
        p.response.report_id = -1;
        let backend = ScriptedBackend::with_features([None, Some(vec![6, 0, 0, 71, 0, 0]), Some(vec![6, 0, 0, 72, 0, 0])], []);
        let state = backend.state.clone();
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let empty = reader.read_with_retry(&p, &interfaces);
        assert_eq!(empty.status, ReadingStatus::Offline);
        assert_eq!(empty.detail["read_report_id"], 0);
        assert_eq!(empty.detail["read_report_id_source"], "default");
        p.response.report_id = 6;
        let inherited = reader.read_with_retry(&p, &interfaces);
        assert_eq!(inherited.detail["read_report_id_source"], "response.report_id");
        assert_eq!(inherited.percent, Some(71));
        p.request.read_report_id = Some(4);
        let explicit = reader.read_with_retry(&p, &interfaces);
        assert_eq!(explicit.detail["read_report_id_source"], "request.read_report_id");
        assert_eq!(explicit.percent, Some(72));
        let history = state.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(history.feature_reads, vec![(Some(6), 0), (Some(6), 6), (Some(6), 4)]);
        assert!(history.feature_writes.is_empty());
    }

    #[test]
    fn alternate_pid_uses_one_identity_one_query_and_shared_cache() -> std::result::Result<(), String> {
        let mut p = exchange_test_profile();
        let mut alt = p.clone();
        alt.match_.pid += 1;
        alt.request.read_report_id = Some(6);
        alt.response.invalid_raw = vec![99];
        p.alternate_protocol = Some(crate::profiles::protocol_document(&alt).map_err(|e| e.to_string())?);
        let primary = test_interface();
        let backup = HidInterface { product_id: alt.match_.pid, path: "backup".into(), ..primary.clone() };
        assert!(has_matching_interface(&p, std::slice::from_ref(&backup)));
        let backend = ScriptedBackend::with_features([Some(vec![0, 0, 0, 75, 0, 0]), Some(vec![0, 0, 0, 99, 0, 0]), None], []);
        let history = backend.state.clone();
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let fresh = reader.read_with_retry(&p, &[backup.clone(), primary]);
        assert_eq!(fresh.percent, Some(75));
        let invalid = reader.read_with_retry(&p, std::slice::from_ref(&backup));
        assert_eq!(invalid.detail["failure_reason"], "invalid_raw");
        assert_eq!(invalid.percent, Some(75));
        let idle = reader.read_with_retry(&p, &[backup]);
        assert_eq!(idle.key, p.key);
        assert_eq!((idle.status, idle.percent, idle.updated), (ReadingStatus::Sleeping, Some(75), fresh.updated));
        assert_eq!(history.lock().map_err(|_| "lock")?.feature_reads, vec![(Some(6), 0), (Some(6), 6), (Some(6), 6)]);
        Ok(())
    }

    #[test]
    fn win32_failures_keep_their_code_without_multiplying_retries() {
        for (error, used) in [(5, 1), (31, 3), (1460, 3)] {
            let mut p = exchange_test_profile();
            p.request.attempts = 3;
            let opens = Arc::new(AtomicU32::new(0));
            let backend = FailingBackend { error, opens: opens.clone() };
            let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
            let r = reader.read_profile(&p);
            assert_eq!(r.status, ReadingStatus::Error);
            assert_eq!(r.detail["win32_code"], error);
            assert_eq!(r.detail["attempts_used"], used);
            assert_eq!(opens.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn logitech_collections_require_explicit_selection() -> std::result::Result<(), String> {
        let mut p = crate::profiles::custom_profile("logi", "Logitech", 1);
        p.protocol = "logitech_hidpp".into();
        p.match_.vid = 0x046D;
        p.match_.pid = 0xC548;
        let items = [(1, 7), (2, 20)].map(|(usage, len)| HidInterface {
            vendor_id: 0x046D,
            product_id: 0xC548,
            usage_page: 0xFF00,
            usage,
            input_len: len,
            output_len: len,
            feature_len: 0,
            ..test_interface()
        });
        assert!(select_interface(&p, &items).is_err_and(|e| e.contains("0x10") && e.contains("7/7/0") && e.contains("20/20/0")));
        for item in &items {
            p.match_.usage = Some(item.usage);
            assert_eq!(select_interface(&p, &items)?, Some(item));
        }
        Ok(())
    }

    #[test]
    fn noise_only_then_charging_82() {
        let (mut p, items) = p713();
        p.protocol = "hid_exchange".into();
        p.request.write = "output".into();
        p.request.read = "input".into();
        let backend = ScriptedBackend::new([Some(frame(8, 2, 0))]);
        let state = backend.state.clone();
        let mut reader = BatteryReader::new(backend, ConfigStore::new(std::env::temp_dir()));
        let no_data = reader.read_with_retry(&p, &items);
        assert_eq!((no_data.status, no_data.percent), (ReadingStatus::Offline, None));
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .inputs
            .push_back(Some(frame(7, 82, 1)));
        let r = reader.read_with_retry(&p, &items);
        assert_eq!((r.status, r.percent), (ReadingStatus::Charging, Some(82)));
    }
}
