//! Replay the reported OMNI packet prefix. No Windows device or user configuration is opened.
use super::*;
use crate::profiles::{custom_profile, import_protocol, load_profiles, save_profiles};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interface() -> HidInterface {
    HidInterface {
        path: "PRIVATE_PATH".into(),
        vendor_id: 0x0b05,
        product_id: 0x1ace,
        product: "ROG OMNI RECEIVER".into(),
        manufacturer: String::new(),
        serial: "PRIVATE_SERIAL".into(),
        usage_page: 0xff01,
        usage: 1,
        interface_number: 2,
        input_len: 64,
        output_len: 64,
        feature_len: 0,
    }
}

fn query() -> Vec<u8> {
    let mut data = vec![3, 0x12, 7];
    data.resize(64, 0);
    data
}

fn profile() -> Result<DeviceProfile> {
    let doc = serde_json::from_str(include_str!("../../tests/fixtures/rog-omni-mouse.json"))?;
    Ok(import_protocol(&custom_profile("omni", "OMNI", 1), &doc)?)
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Fault {
    #[default]
    None,
    Arm,
    Write,
    Timeout,
}

#[derive(Clone, Default)]
struct Replay {
    first: Fault,
    opens: Arc<AtomicUsize>,
    closes: Arc<AtomicUsize>,
}

struct Lock;
impl HidLock for Lock {}
impl HidBackend for Replay {
    fn enumerate(&mut self) -> Result<Vec<HidInterface>> {
        Ok(vec![interface()])
    }
    fn open(&mut self, selected: &HidInterface, options: OpenOptions) -> Result<Box<dyn HidDevice>> {
        assert_eq!(selected, &interface());
        assert!(options.read && options.write);
        let round = self.opens.fetch_add(1, Ordering::SeqCst);
        assert_eq!(self.closes.load(Ordering::SeqCst), round);
        Ok(Box::new(Receiver {
            fault: if round == 0 { self.first } else { Fault::None },
            closes: self.closes.clone(),
            armed: false,
            sent: false,
            reads: 0,
            code: 0,
        }))
    }
    fn lock(&mut self, _: &str, _: u32) -> Result<Option<Box<dyn HidLock>>> {
        Ok(Some(Box::new(Lock)))
    }
    fn duplicate(&self) -> Self {
        self.clone()
    }
}

struct Receiver {
    fault: Fault,
    closes: Arc<AtomicUsize>,
    armed: bool,
    sent: bool,
    reads: usize,
    code: u32,
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.closes.fetch_add(1, Ordering::SeqCst);
    }
}

impl HidDevice for Receiver {
    fn prepare_input(&mut self) -> Result<()> {
        assert!(!self.armed && !self.sent);
        if self.fault == Fault::Arm {
            self.code = 5;
            return Err(BatteryTrayError::Hid("prearm denied".into()));
        }
        self.armed = true;
        Ok(())
    }
    fn write_interrupt(&mut self, bytes: &[u8]) -> Result<bool> {
        assert!(self.armed && !self.sent);
        assert_eq!(bytes, query());
        self.sent = true;
        if self.fault == Fault::Write {
            self.code = 31;
        }
        Ok(self.code == 0)
    }
    fn write_output(&mut self, _: &[u8]) -> Result<bool> {
        assert!(!self.armed && !self.sent);
        self.code = 31;
        Ok(false)
    }
    fn read_input(&mut self, _: u32) -> Result<Option<Vec<u8>>> {
        assert!(self.sent && self.code == 0);
        if self.fault == Fault::Timeout {
            return Ok(None);
        }
        self.reads += 1;
        let mut bytes = match self.reads {
            1 => vec![3, 0x12, 8, 0, 0, 99], // unrelated notification
            2 => vec![3, 0x12, 7, 0, 0, 0x1e, 2, 0x14, 0xb2, 0x0e],
            _ => return Ok(None),
        };
        bytes.resize(64, 0);
        Ok(Some(bytes))
    }
    fn set_feature(&mut self, _: &[u8]) -> Result<bool> {
        unreachable!()
    }
    fn get_feature(&mut self, _: Option<usize>, _: u8) -> Result<Option<Vec<u8>>> {
        unreachable!()
    }
    fn last_error(&self) -> u32 {
        self.code
    }
}

#[test]
fn omni_wizard_export_save_reload_and_tray_use_the_same_query() -> Result<()> {
    let p = profile()?;
    let (reading, evidence) = wizard_read(Replay::default(), &p);
    assert_eq!(reading.percent, Some(30));
    assert_eq!(reading.detail["ignored_reports"], 1);
    let wire = &evidence["wire"];
    assert_eq!(wire[0]["operation"], "arm_input");
    assert_eq!(wire[1]["operation"], "output_interrupt");
    assert_eq!(wire[1]["hex"], hex_dump(&query()));
    assert_eq!(wire[2]["operation"], "input");
    assert!(wire[2]["hex"].as_str().is_some_and(|s| s.starts_with("03 12 07 00 00 1E")));
    assert!(!evidence.to_string().contains("PRIVATE"));
    let probe = crate::device_api::protocol_probe_result(&p, &reading, Some(30));
    assert_eq!(probe["protocol_ok"], true);
    assert_eq!(probe["freshness_verified"], false);
    let dir = tempfile::tempdir()?;
    save_profiles(&ConfigStore::new(dir.path().into()), std::slice::from_ref(&p))?;
    let store = ConfigStore::new(dir.path().into());
    let saved = load_profiles(&store);
    assert_eq!(protocol_document(&saved[0])?, protocol_document(&p)?);
    let readings = BatteryReader::new(Replay::default(), store).read_all(None);
    assert_eq!(readings[0].percent, Some(30));
    Ok(())
}

#[test]
fn omni_raw_and_decoded_diagnostics_keep_transport_and_identity() -> Result<()> {
    let mut p = profile()?;
    p.protocol = "hid_exchange".into();
    let raw = raw_attempt(Replay::default(), &interface(), &p, Value::Null);
    assert_eq!(raw["raw_exchange_completed"], true);
    assert_eq!(raw["candidate_read"], false);
    let ops = raw["wire_trace"]
        .as_array()
        .ok_or("wire_trace")?
        .iter()
        .filter_map(|event| event["operation"].as_str())
        .filter(|op| !matches!(*op, "lock" | "open"))
        .collect::<Vec<_>>();
    assert!(ops.starts_with(&["arm_input", "output_interrupt", "input"]), "{ops:?}");
    let decoded = candidate_attempt(Replay::default(), &interface(), p.clone(), Value::Null);
    assert_eq!(decoded["freshness_check"]["successful_query_writes"], 2);
    assert_eq!(decoded["readings"][1]["percent"], 30);
    assert_eq!(decoded["protocol"]["request"]["input_before_output"], true);
    let mut options = AnalyzeOptions::default();
    p.request.input_before_output = false;
    assert_eq!(raw_output_settings(&options, &p), ("interrupt", false));
    options.input_interface_ids.push("extra".into());
    assert_eq!(raw_output_settings(&options, &p), ("interrupt", true));
    options.output_method = Some("control".into());
    assert_eq!(raw_output_settings(&options, &p), ("control", true));
    Ok(())
}

#[test]
fn omni_retry_after_write_failure_or_timeout_releases_pending_read() -> Result<()> {
    let mut p = profile()?;
    p.request.attempts = 2;
    p.request.timeout_ms = 50;
    for first in [Fault::Write, Fault::Timeout] {
        let backend = Replay { first, ..Replay::default() };
        let (reading, evidence) = wizard_read(backend.clone(), &p);
        assert_eq!(reading.percent, Some(30));
        assert_eq!(reading.detail["attempts_used"], 2);
        assert_eq!(backend.closes.load(Ordering::SeqCst), 2);
        if first == Fault::Write {
            let failure = &evidence["wire"][1];
            assert_eq!(failure["operation"], "output_interrupt");
            assert_eq!(failure["ok"], false);
            assert_eq!(failure["win32_code"], 31);
            assert!(failure["hex"].is_null());
        }
    }
    Ok(())
}

#[test]
fn omni_failed_prearm_stops_before_write_and_legacy_json_stays_control() -> Result<()> {
    let p = profile()?;
    let (reading, evidence) = wizard_read(Replay { first: Fault::Arm, ..Replay::default() }, &p);
    assert_eq!(reading.detail["win32_code"], 5);
    assert_eq!(evidence["wire"], json!([{"operation":"arm_input","ok":false,"win32_code":5,"hex":null}]));
    let mut doc = protocol_document(&p)?;
    let request = doc["request"].as_object_mut().ok_or("request")?;
    request.remove("output_method");
    request.remove("input_before_output");
    let legacy = import_protocol(&p, &doc)?;
    let (failed, trace) = wizard_read(Replay::default(), &legacy);
    assert_eq!(failed.detail["win32_code"], 31);
    assert_eq!(trace["wire"][0]["operation"], "output");
    assert!(!trace.to_string().contains("output_interrupt"));
    Ok(())
}
