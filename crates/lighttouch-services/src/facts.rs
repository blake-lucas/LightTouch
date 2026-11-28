//! What iOS itself reports about a running device, in plain words, for the Tools view's Info tab: lockdown's values
//! (name, iOS, model, identity, radios) and the media area's capacity from AFC.
use crate::Result;
use crate::apps::Guest;
use plist::Value;

/// (label, value) rows in reading order; values iOS doesn't report are left out.
pub fn device_facts(guest: &mut Guest) -> Result<Vec<(String, String)>> {
    let xml = guest.lockdown_values()?;
    let values = Value::from_reader(std::io::Cursor::new(xml))?;
    let dict = values.as_dictionary().cloned().unwrap_or_default();
    let mut rows = lockdown_rows(&dict);
    if let Ok(mut afc) = guest.media() {
        let number = |afc: &mut crate::afc::Afc, key: &str| {
            afc.device_info(key).ok().flatten().and_then(|v| v.parse::<u64>().ok())
        };
        if let Some(total) = number(&mut afc, "FSTotalBytes") {
            rows.push(("Capacity".into(), size(total)));
        }
        if let Some(free) = number(&mut afc, "FSFreeBytes") {
            rows.push(("Available".into(), size(free)));
        }
    }
    Ok(rows)
}

fn size(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.2} GB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.0} MB", bytes as f64 / (1u64 << 20) as f64)
    }
}

/// The lockdown values worth showing, in order, with friendly labels.
pub fn lockdown_rows(dict: &plist::Dictionary) -> Vec<(String, String)> {
    let text = |key: &str| -> Option<String> {
        match dict.get(key)? {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Value::Integer(i) => Some(i.to_string()),
            Value::Boolean(b) => Some(if *b { "Yes" } else { "No" }.into()),
            _ => None,
        }
    };
    let mut rows = Vec::new();
    let mut push = |label: &str, value: Option<String>| {
        if let Some(v) = value {
            rows.push((label.to_string(), v));
        }
    };
    push("Name", text("DeviceName"));
    let ios = match (text("ProductVersion"), text("BuildVersion")) {
        (Some(v), Some(b)) => Some(format!("{v} ({b})")),
        (v, _) => v,
    };
    push("iOS", ios);
    let model = match (text("ModelNumber"), text("RegionInfo")) {
        (Some(m), Some(r)) => Some(format!("{m}{r}")),
        (m, _) => m,
    };
    push("Model number", model);
    push("Product type", text("ProductType"));
    push("Hardware model", text("HardwareModel"));
    push("Serial number", text("SerialNumber"));
    push("UDID", text("UniqueDeviceID"));
    let ecid = dict.get("UniqueChipID").and_then(Value::as_unsigned_integer).map(|n| format!("{n:X}"));
    push("ECID", ecid);
    push("Wi-Fi address", text("WiFiAddress"));
    push("Bluetooth address", text("BluetoothAddress"));
    push("IMEI", text("InternationalMobileEquipmentIdentity"));
    push("ICCID", text("IntegratedCircuitCardIdentity"));
    push("Phone number", text("PhoneNumber"));
    push("Modem firmware", text("BasebandVersion"));
    push("Boot loader", text("FirmwareVersion"));
    push("CPU architecture", text("CPUArchitecture"));
    push("Activation", text("ActivationState"));
    push("Time zone", text("TimeZone"));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_use_plain_labels_and_skip_what_is_missing() {
        let mut d = plist::Dictionary::new();
        d.insert("DeviceName".into(), Value::from("iPod"));
        d.insert("ProductVersion".into(), Value::from("3.1.3"));
        d.insert("BuildVersion".into(), Value::from("7E18"));
        d.insert("ModelNumber".into(), Value::from("MB528"));
        d.insert("RegionInfo".into(), Value::from("LL/A"));
        d.insert("UniqueChipID".into(), Value::from(255u64));
        let rows = lockdown_rows(&d);
        assert_eq!(rows[0], ("Name".into(), "iPod".into()));
        assert!(rows.contains(&("iOS".into(), "3.1.3 (7E18)".into())));
        assert!(rows.contains(&("Model number".into(), "MB528LL/A".into())));
        assert!(rows.contains(&("ECID".into(), "FF".into())));
        assert!(!rows.iter().any(|(l, _)| l == "IMEI"));
    }
}
