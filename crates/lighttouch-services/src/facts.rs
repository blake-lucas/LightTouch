//! What a running device reports about itself, for the Tools view's Info tab, as a developer's table: the emulated
//! machine, whether the whole file system is reachable (afc2), every value in lockdown's default domain by key, a few
//! other lockdown domains, and the media area's disk numbers from AFC. Values are shown as iOS gives them; nested
//! ones as compact JSON.
use crate::Result;
use crate::apps::Guest;
use plist::Value;

/// Other lockdown domains worth a row each (absent ones are left out: iOS 3 has fewer).
const DOMAINS: &[&str] = &["com.apple.disk_usage", "com.apple.mobile.battery", "com.apple.international"];

/// The engine's machine (`-M`) and screen for a board, as the engine's `qemu_ios_device_info` table has them.
pub fn emulated_machine(board: &str) -> Option<String> {
    let (machine, w, h) = match board {
        "n72ap" => ("iPod-Touch", 320, 480),
        "n45ap" => ("iPod-Touch-1G", 320, 480),
        "m68ap" => ("iPhone-2G", 320, 480),
        "n18ap" => ("n18", 320, 480),
        "n88ap" => ("n88", 320, 480),
        "k48ap" => ("ipad1", 1024, 768),
        "n81ap" => ("iPod-Touch-4G", 640, 960),
        "n90ap" => ("iPhone-4", 640, 960),
        "n42ap" => ("iPhone-5", 640, 1136),
        _ => return None,
    };
    Some(format!("{machine}, {w}x{h}"))
}

/// (key, value) rows in reading order. `board` adds the emulated machine first.
pub fn device_facts(guest: &mut Guest, board: Option<&str>) -> Result<Vec<(String, String)>> {
    let mut rows = Vec::new();
    if let Some(machine) = board.and_then(emulated_machine) {
        rows.push(("Emulated machine".to_string(), machine));
    }
    let root = guest.root().ok().flatten().is_some();
    rows.push((
        "Root file access".into(),
        if root { "yes (whole file system, afc2)" } else { "no (Media folder only)" }.into(),
    ));
    let xml = guest.lockdown_values()?;
    let values = Value::from_reader(std::io::Cursor::new(xml))?;
    rows.extend(value_rows(&values.as_dictionary().cloned().unwrap_or_default()));
    for domain in DOMAINS {
        if let Ok(value) = guest.lockdown_domain(domain) {
            if value.as_dictionary().is_none_or(|d| !d.is_empty()) {
                rows.push((domain.to_string(), text(&value)));
            }
        }
    }
    if let Ok(mut afc) = guest.media() {
        if let Ok(info) = afc.device_infos() {
            let map: serde_json::Map<String, serde_json::Value> =
                info.into_iter().map(|(k, v)| (k, serde_json::Value::String(v))).collect();
            if !map.is_empty() {
                rows.push(("Disk".into(), serde_json::Value::Object(map).to_string()));
            }
        }
    }
    Ok(rows)
}

/// Every key of a lockdown dictionary, sorted, with its value as text.
pub fn value_rows(dict: &plist::Dictionary) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = dict.iter().map(|(k, v)| (k.clone(), text(v))).collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

/// A value as one line: plain for strings, numbers and booleans, base64 for data, compact JSON for the rest.
fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Dictionary(_) | Value::Array(_) => json(value).to_string(),
        other => match json(other) {
            serde_json::Value::String(s) => s,
            v => v.to_string(),
        },
    }
}

fn json(value: &Value) -> serde_json::Value {
    use serde_json::Value as J;
    match value {
        Value::String(s) => J::String(s.clone()),
        Value::Boolean(b) => J::Bool(*b),
        Value::Integer(i) => i.as_unsigned().map(J::from).or_else(|| i.as_signed().map(J::from)).unwrap_or(J::Null),
        Value::Real(r) => serde_json::Number::from_f64(*r).map_or(J::Null, J::Number),
        Value::Data(d) => J::String(base64(d)),
        Value::Date(d) => J::String(d.to_xml_format()),
        Value::Uid(u) => J::from(u.get()),
        Value::Array(a) => J::Array(a.iter().map(json).collect()),
        Value::Dictionary(d) => J::Object(d.iter().map(|(k, v)| (k.clone(), json(v))).collect()),
        _ => J::Null,
    }
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n =
            (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= chunk.len() { T[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_shows_sorted_with_nested_values_as_json() {
        let mut d = plist::Dictionary::new();
        d.insert("ProductVersion".into(), Value::from("3.1.3"));
        d.insert("ActivationState".into(), Value::from("Activated"));
        d.insert("UniqueChipID".into(), Value::from(577131925675u64));
        d.insert("PasswordProtected".into(), Value::from(false));
        d.insert("SoftwareBehavior".into(), Value::Data(vec![0; 16]));
        let mut nested = plist::Dictionary::new();
        nested.insert("Model".into(), Value::from("iPod2,1"));
        d.insert("Disk".into(), Value::Dictionary(nested));
        let rows = value_rows(&d);
        let keys: Vec<&str> = rows.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            ["ActivationState", "Disk", "PasswordProtected", "ProductVersion", "SoftwareBehavior", "UniqueChipID"]
        );
        assert_eq!(rows[1].1, r#"{"Model":"iPod2,1"}"#);
        assert_eq!(rows[2].1, "false");
        assert_eq!(rows[4].1, "AAAAAAAAAAAAAAAAAAAAAA==");
        assert_eq!(rows[5].1, "577131925675");
    }

    #[test]
    fn machines_follow_the_engine_table() {
        assert_eq!(emulated_machine("n72ap").as_deref(), Some("iPod-Touch, 320x480"));
        assert_eq!(emulated_machine("n90ap").as_deref(), Some("iPhone-4, 640x960"));
        assert!(emulated_machine("x").is_none());
    }
}
