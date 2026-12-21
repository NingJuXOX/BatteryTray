//! Grouped view of the connected HID devices for the add-device flow.
//!
//! One physical receiver exposes several HID interfaces (keyboard, mouse,
//! vendor collection, ...). The wizard lets the user pick a *device*, so the
//! interfaces are grouped into one row. A serial number is the best identity.
//! Devices that do not report one are grouped by VID, PID and product name:
//! Windows gives every collection its own instance id, and listing those as
//! separate devices is what made the picker show the same receiver many times.

use crate::battery::HidInterface;
use crate::descriptor::profile_from_standard_battery;
use crate::platform::hid::{enumerate_hid, standard_battery_fields};
use crate::profiles::{custom_profile, DeviceProfile};
use crate::Result;

/// Maximum number of interfaces quoted in the AI prompt.
const MAX_PROMPT_INTERFACES: usize = 8;

/// A read-only candidate derived from a standard battery field in a HID report
/// descriptor. It remains a suggestion until the live read is confirmed.
#[derive(Debug, Clone)]
pub struct DiscoveredBattery {
    pub profile: DeviceProfile,
    pub evidence: String,
}

/// One physical device with all of its HID interfaces.
#[derive(Debug, Clone)]
pub struct DeviceCandidate {
    /// Identity used to keep the list selection: VID, PID and serial when the
    /// device exposes one, otherwise VID, PID and the product name.
    pub id: String,
    /// Windows instance id of the first interface.
    pub instance: String,
    /// Product string, or a generic label when the device reports none.
    pub name: String,
    /// Manufacturer string.
    pub manufacturer: String,
    /// Serial number, empty when the device does not expose one.
    pub serial: String,
    /// USB vendor ID.
    pub vid: u16,
    /// USB product ID.
    pub pid: u16,
    /// Interfaces sorted by interface number.
    pub interfaces: Vec<HidInterface>,
}

impl DeviceCandidate {
    /// One line for the device list.
    ///
    /// `fresh` marks a device that appeared after the list was opened, which is
    /// how the "unplug and replug to confirm" hint pays off.
    pub fn label(&self, fresh: bool) -> String {
        let mut text = format!("{}    {:04X}:{:04X}    {} 个接口", self.name, self.vid, self.pid, self.interfaces.len());
        if !self.serial.is_empty() {
            text.push_str(&format!("    SN {}", self.serial));
        }
        if fresh {
            text.push_str("    · 刚接入");
        }
        text
    }

    /// Evidence block injected into the AI prompt.
    pub fn evidence(&self) -> String {
        let mut lines = vec![format!("- VID/PID：0x{:04X} / 0x{:04X}", self.vid, self.pid)];
        if !self.manufacturer.is_empty() {
            lines.push(format!("- 制造商：{}", self.manufacturer));
        }
        if !self.serial.is_empty() {
            lines.push(format!("- 序列号：{}", self.serial));
        }
        lines.push(format!("- 系统设备实例：{}", self.instance));
        for (index, item) in self.interfaces.iter().take(MAX_PROMPT_INTERFACES).enumerate() {
            lines.push(format!(
                "- 接口 {}：MI={} · Usage 0x{:04X}:0x{:04X} · Input {}B / Output {}B / Feature {}B",
                index + 1,
                item.interface_number,
                item.usage_page,
                item.usage,
                item.input_len,
                item.output_len,
                item.feature_len
            ));
        }
        if self.interfaces.len() > MAX_PROMPT_INTERFACES {
            lines.push(format!("- 另有 {} 个接口未列出", self.interfaces.len() - MAX_PROMPT_INTERFACES));
        }
        lines.push("- 接口仅为候选；Feature 存在不证明电量走 Feature，可依据官方调用链改选。".to_owned());
        lines.push(format!("- 接口路径：{}", self.best_interface().map(|item| item.path.clone()).unwrap_or_default()));
        lines.join("\n")
    }

    /// The interface most likely to serve battery queries.
    pub fn best_interface(&self) -> Option<&HidInterface> {
        self.interfaces.iter().max_by_key(|item| {
            let pair = item.input_len.min(item.output_len);
            let capacity = pair.max(item.feature_len);
            // Size is evidence of a control channel even on generic desktop pages.
            // Keep known short vendor channels ahead of small keyboard reports.
            let tier = match capacity {
                64.. => 3,
                16.. => 2,
                1.. => 1,
                _ => 0,
            };
            (tier, item.usage_page >= 0xff00, capacity, pair > 0, std::cmp::Reverse(&item.path))
        })
    }

    /// Builds a profile pre-filled with everything already known about the
    /// device; the AI (or the user) only has to supply the protocol fields.
    pub fn seed_profile(&self, key: &str, uid: u32) -> DeviceProfile {
        let mut profile = custom_profile(key, &self.name, uid);
        profile.match_.vid = self.vid;
        profile.match_.pid = self.pid;
        if let Some(interface) = self.best_interface() {
            profile.match_.interface_number = interface.interface_number;
            profile.match_.usage_page = Some(interface.usage_page);
            profile.match_.usage = Some(interface.usage);
            profile.match_.input_len = interface.input_len;
            profile.match_.output_len = interface.output_len;
            profile.match_.feature_len = interface.feature_len;
            let pair = interface.input_len.min(interface.output_len);
            profile.protocol = if interface.feature_len > 0 && interface.feature_len >= pair {
                "hid_feature".to_owned()
            } else {
                "hid_output_input".to_owned()
            };
        }
        // The product string is evidence for the prompt, not a match rule.
        // Copying the whole name into product_contains rejects the device as
        // soon as the driver changes that string.
        profile
    }

    /// Asks Windows' HID parser for standard Generic Device Controls Battery
    /// Strength fields on the present interfaces. Parser failures are skipped:
    /// an unusual device must not hide the candidate from the normal flow.
    pub fn standard_battery(&self, key: &str, uid: u32) -> Option<DiscoveredBattery> {
        for (index, interface) in self.interfaces.iter().enumerate() {
            let Ok(fields) = standard_battery_fields(&interface.path) else {
                continue;
            };
            for field in fields {
                let Some(profile) = profile_from_standard_battery(interface, &field, key, &self.name, uid) else {
                    continue;
                };
                let evidence = format!(
                    "- 自动识别（接口 {}）：{}；已填入只读候选，试读并确认真实电量后才能保存",
                    index + 1,
                    field.describe()
                );
                return Some(DiscoveredBattery { profile, evidence });
            }
        }
        None
    }
}

/// Enumerates every present HID device, grouped by physical device.
pub fn candidates() -> Result<Vec<DeviceCandidate>> {
    Ok(group_interfaces(enumerate_hid()?))
}

fn group_interfaces(interfaces: Vec<HidInterface>) -> Vec<DeviceCandidate> {
    let mut grouped: Vec<DeviceCandidate> = Vec::new();
    for interface in interfaces {
        let id = group_key(&interface);
        match grouped.iter_mut().find(|item| item.id == id) {
            Some(item) => item.interfaces.push(interface),
            None => grouped.push(DeviceCandidate {
                id,
                instance: instance_of(&interface.path),
                name: display_name(&interface),
                manufacturer: interface.manufacturer.clone(),
                serial: interface.serial.clone(),
                vid: interface.vendor_id,
                pid: interface.product_id,
                interfaces: vec![interface],
            }),
        }
    }
    for item in &mut grouped {
        item.interfaces.sort_by_key(|interface| interface.interface_number);
    }
    grouped.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then(left.vid.cmp(&right.vid))
            .then(left.pid.cmp(&right.pid))
            .then(left.id.cmp(&right.id))
    });
    grouped
}

/// Identity of a physical device.
///
/// Every collection of one unit reports the same serial, so the serial is the
/// best identity. Devices without one cannot use the HID path: each collection
/// gets a different instance id (`...&0000`, `...&0001`), which split one
/// receiver into several identical rows. VID, PID and the product name still
/// tell two different products apart. Two units of the same nameless product
/// cannot be told apart in this list, so they share a row.
fn group_key(interface: &HidInterface) -> String {
    let serial = interface.serial.trim();
    if !serial.is_empty() {
        return format!("{:04X}:{:04X}:{serial}", interface.vendor_id, interface.product_id);
    }
    format!("{:04X}:{:04X}:{}", interface.vendor_id, interface.product_id, display_name(interface).to_lowercase())
}

/// Extracts the Windows instance id: the third `#`-separated path segment.
fn instance_of(path: &str) -> String {
    let mut parts = path.split('#');
    parts.next();
    parts.next();
    parts.next().unwrap_or(path).to_owned()
}

fn display_name(interface: &HidInterface) -> String {
    if !interface.product.trim().is_empty() {
        return interface.product.trim().to_owned();
    }
    if !interface.manufacturer.trim().is_empty() {
        return interface.manufacturer.trim().to_owned();
    }
    format!("未命名设备 {:04X}:{:04X}", interface.vendor_id, interface.product_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_id_is_the_third_segment() {
        let path = r"\\?\hid#vid_374a&pid_a322&mi_01&col02#8&1f4b2c3d&0&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(instance_of(path), "8&1f4b2c3d&0&0001");
        assert_eq!(instance_of("no-separators"), "no-separators");
    }

    #[test]
    fn collections_of_one_receiver_share_a_row() {
        let mouse =
            sample_interface(r"\\?\hid#vid_374a&pid_a322&mi_01&col01#9&2e780d70&0&0000#{guid}", 0x374A, 0xA322, "VK M5", "", 1);
        let vendor = sample_interface(r"\\?\hid#vid_374a&pid_a322&mi_02#9&aa0cfae&0&0000#{guid}", 0x374A, 0xA322, "VK M5", "", 2);
        let other =
            sample_interface(r"\\?\hid#vid_374a&pid_a322&mi_00#9&other&0&0000#{guid}", 0x374A, 0xA322, "Other Mouse", "", 0);
        assert_eq!(group_key(&mouse), group_key(&vendor));
        assert_ne!(group_key(&mouse), group_key(&other));
        let grouped = group_interfaces(vec![vendor, mouse, other]);
        assert_eq!(grouped.len(), 2);
        let receiver = grouped.iter().find(|item| item.name == "VK M5");
        assert!(receiver.is_some(), "receiver row missing");
        if let Some(receiver) = receiver {
            assert_eq!(receiver.interfaces.len(), 2);
            assert_eq!(receiver.interfaces[0].interface_number, 1);
            assert!(receiver.label(false).contains("2 个接口"));
        }
    }

    #[test]
    fn serial_keeps_two_units_apart() {
        let left = sample_interface("left", 0x1CA6, 0x300A, "AE64 Pro", "A", 0);
        let right = sample_interface("right", 0x1CA6, 0x300A, "AE64 Pro", "B", 0);
        assert_ne!(group_key(&left), group_key(&right));
    }

    fn sample_interface(path: &str, vid: u16, pid: u16, product: &str, serial: &str, interface_number: i16) -> HidInterface {
        HidInterface {
            path: path.to_owned(),
            vendor_id: vid,
            product_id: pid,
            product: product.to_owned(),
            manufacturer: String::new(),
            serial: serial.to_owned(),
            usage_page: 1,
            usage: 6,
            input_len: 8,
            output_len: 0,
            feature_len: 0,
            interface_number,
        }
    }

    #[test]
    fn feature_capacity_beats_first_collection_and_tiny_vendor_channels() {
        let mut small = sample_interface("a", 0x1532, 190, "Mouse", "", 0);
        small.feature_len = 1;
        let mut large = small.clone();
        large.path = "b".into();
        large.feature_len = 91;
        large.usage = 2;
        let mut vendor = small.clone();
        vendor.path = "c".into();
        vendor.usage_page = 0xff01;
        vendor.output_len = 8;
        let mut candidate = group_interfaces(vec![small]).remove(0);
        candidate.interfaces.extend([large, vendor]);
        for _ in 0..3 {
            let p = candidate.seed_profile("mouse", 1);
            assert_eq!(p.match_.feature_len, 91);
            assert_eq!(p.protocol, "hid_feature");
            candidate.interfaces.rotate_left(1);
        }
        candidate.interfaces[2].input_len = 65;
        candidate.interfaces[2].output_len = 65;
        assert_eq!(candidate.seed_profile("mouse", 1).protocol, "hid_output_input");
    }

    #[test]
    fn seed_does_not_copy_the_product_name_into_the_match() {
        let candidate = DeviceCandidate {
            id: "1".to_owned(),
            instance: "1".to_owned(),
            name: "VK M5 Receiver".to_owned(),
            manufacturer: String::new(),
            serial: String::new(),
            vid: 0x374A,
            pid: 0xA322,
            interfaces: vec![HidInterface {
                path: String::new(),
                vendor_id: 0x374A,
                product_id: 0xA322,
                product: "VK M5 Receiver".to_owned(),
                manufacturer: String::new(),
                serial: String::new(),
                usage_page: 0xFF00,
                usage: 1,
                input_len: 0,
                output_len: 0,
                feature_len: 32,
                interface_number: 1,
            }],
        };
        let profile = candidate.seed_profile("vk_m5", 3);
        assert!(profile.match_.product_contains.is_empty());
        assert_eq!(profile.match_.interface_number, 1);
        assert_eq!(profile.protocol, "hid_feature");
    }
}
