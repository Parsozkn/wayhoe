//! Parsers for nmcli / bluetoothctl / pactl output, shared by the Control
//! Center and the Settings app. Pure functions, no I/O.

#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Item {
    /// SSID, MAC address or pactl device name
    pub id: String,
    pub label: String,
    pub active: bool,
    /// Wi-Fi: needs a password; Bluetooth: already paired
    pub secure: bool,
    /// Wi-Fi: has a saved profile
    pub known: bool,
    /// 0..100 signal for Wi-Fi
    pub signal: u8,
    /// Sound: 0 outputs, 1 inputs. Wi-Fi: 1 for wired connections
    pub section: u8,
}

/// Splits one `nmcli -t` line (colons inside values are escaped as `\:`).
pub fn nmcli_fields(l: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for c in l.chars() {
        match (esc, c) {
            (false, '\\') => esc = true,
            (false, ':') => out.push(String::new()),
            (_, c) => {
                out.last_mut().unwrap().push(c);
                esc = false;
            }
        }
    }
    out
}

/// `nmcli -t -f IN-USE,SSID,SIGNAL,SECURITY dev wifi list` + saved profile names.
pub fn parse_wifi(list: &str, saved: &str) -> Vec<Item> {
    let known: Vec<String> = saved.lines().map(|l| nmcli_fields(l)[0].clone()).collect();
    let mut items: Vec<Item> = vec![];
    for l in list.lines() {
        let f = nmcli_fields(l);
        if f.len() < 4 || f[1].is_empty() {
            continue;
        }
        let item = Item {
            id: f[1].clone(),
            label: f[1].clone(),
            active: f[0] == "*",
            secure: !f[3].is_empty() && f[3] != "--",
            known: known.contains(&f[1]),
            signal: f[2].parse().unwrap_or(0),
            section: 0,
        };
        // one row per SSID: keep the in-use / strongest access point
        match items.iter_mut().find(|i| i.id == item.id) {
            Some(i) if item.active || (!i.active && item.signal > i.signal) => *i = item,
            Some(_) => {}
            None => items.push(item),
        }
    }
    items.sort_by(|a, b| b.active.cmp(&a.active).then(b.known.cmp(&a.known)).then(b.signal.cmp(&a.signal)));
    items
}

/// `nmcli -t -f NAME,TYPE,DEVICE con show` wired rows (shown above the networks).
pub fn parse_wired(cons: &str) -> Vec<Item> {
    cons.lines()
        .map(nmcli_fields)
        .filter(|f| f.len() >= 3 && f[1] == "802-3-ethernet")
        .map(|f| Item { id: f[0].clone(), label: f[0].clone(), active: !f[2].is_empty(), secure: false, known: true, signal: 100, section: 1 })
        .collect()
}

/// `bluetoothctl devices [Paired|Connected]` lines: "Device AA:BB:.. Name".
pub fn parse_bt(all: &str, paired: &str, connected: &str) -> Vec<Item> {
    let macs = |s: &str| -> Vec<String> { s.lines().filter_map(|l| l.strip_prefix("Device ")?.split_whitespace().next().map(String::from)).collect() };
    let (paired, connected) = (macs(paired), macs(connected));
    let mut items: Vec<Item> = all
        .lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("Device ")?;
            let (mac, name) = rest.split_once(' ').unwrap_or((rest, rest));
            valid_mac(mac).then(|| Item {
                id: mac.to_string(),
                label: name.to_string(),
                active: connected.iter().any(|m| m == mac),
                secure: paired.iter().any(|m| m == mac),
                known: false,
                signal: 0,
                section: 0,
            })
        })
        .collect();
    items.sort_by(|a, b| b.active.cmp(&a.active).then(b.secure.cmp(&a.secure)));
    items
}

pub fn valid_mac(m: &str) -> bool {
    m.len() == 17 && m.split(':').count() == 6 && m.split(':').all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// `pactl -f json list sinks|sources` (monitors skipped).
pub fn parse_pactl(json: &str, default: &str, section: u8) -> Vec<Item> {
    let v: Vec<serde_json::Value> = serde_json::from_str(json).unwrap_or_default();
    v.iter()
        .filter_map(|d| {
            let name = d.get("name")?.as_str()?;
            if name.ends_with(".monitor") {
                return None;
            }
            let label = d.get("description").and_then(|x| x.as_str()).unwrap_or(name);
            Some(Item { id: name.into(), label: label.into(), active: name == default.trim(), secure: false, known: false, signal: 0, section })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wifi_rows() {
        let list = "*:Home\\:5G:72:WPA2\n :Home\\:5G:40:WPA2\n :Cafe:55:\n :Office:80:WPA2 WPA3\n :::\n";
        let saved = "Office:802-11-wireless:\nKablolu bağlantı 1:802-3-ethernet:enp5s0\n";
        let v = parse_wifi(list, saved);
        let ids: Vec<&str> = v.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["Home:5G", "Office", "Cafe"]);
        assert!(v[0].active && v[0].secure && v[0].signal == 72);
        assert!(v[1].known && !v[2].secure);
        let wired = parse_wired(saved);
        assert_eq!(wired.len(), 1);
        assert!(wired[0].active && wired[0].label == "Kablolu bağlantı 1");
    }

    #[test]
    fn bluetooth_rows() {
        let all = "Device AA:BB:CC:DD:EE:01 AirPods Pro\nDevice AA:BB:CC:DD:EE:02 Keyboard\nDevice bad;rm Evil\n";
        let v = parse_bt(all, "Device AA:BB:CC:DD:EE:01 AirPods Pro\n", "Device AA:BB:CC:DD:EE:01 AirPods Pro\n");
        assert_eq!(v.len(), 2);
        assert!(v[0].active && v[0].secure && v[0].label == "AirPods Pro");
        assert!(!v[1].secure);
    }

    #[test]
    fn sound_rows() {
        let j = r#"[{"name":"a.analog","description":"Speakers"},{"name":"a.analog.monitor","description":"Monitor"},{"name":"b","description":"HDMI"}]"#;
        let v = parse_pactl(j, "b\n", 0);
        assert_eq!(v.len(), 2);
        assert!(!v[0].active && v[1].active && v[1].label == "HDMI");
    }
}
