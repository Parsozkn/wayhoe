//! Control Center detail panes: Wi-Fi networks, Bluetooth devices and sound
//! devices. Lists come from nmcli / bluetoothctl / pactl on a background thread.
use super::{
    control_center::{run_tool, StatusPoller},
    draw::{fill_circle, fill_rrect, line, tiny_skia::Pixmap, Rgba, Weight},
    Resources, Theme,
};
use smithay::utils::{Logical, Point, Rectangle};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Pane {
    Wifi,
    Bluetooth,
    Sound,
}

pub use super::netparse::*;

fn fetch(pane: Pane) -> Vec<Item> {
    match pane {
        Pane::Wifi => {
            let cons = run_tool("nmcli", &["-t", "-f", "NAME,TYPE,DEVICE", "con", "show"]).unwrap_or_default();
            let mut v = parse_wired(&cons);
            let list = run_tool("nmcli", &["-t", "-f", "IN-USE,SSID,SIGNAL,SECURITY", "dev", "wifi", "list", "--rescan", "auto"]).unwrap_or_default();
            v.extend(parse_wifi(&list, &cons));
            v
        }
        Pane::Bluetooth => {
            let all = run_tool("bluetoothctl", &["devices"]).unwrap_or_default();
            let paired = run_tool("bluetoothctl", &["devices", "Paired"]).unwrap_or_default();
            let conn = run_tool("bluetoothctl", &["devices", "Connected"]).unwrap_or_default();
            parse_bt(&all, &paired, &conn)
        }
        Pane::Sound => {
            let ds = run_tool("pactl", &["get-default-sink"]).unwrap_or_default();
            let dm = run_tool("pactl", &["get-default-source"]).unwrap_or_default();
            let mut v = parse_pactl(&run_tool("pactl", &["-f", "json", "list", "sinks"]).unwrap_or_default(), &ds, 0);
            v.extend(parse_pactl(&run_tool("pactl", &["-f", "json", "list", "sources"]).unwrap_or_default(), &dm, 1));
            v
        }
    }
}

const HEADER: i32 = 48;
const ROW: i32 = 36;
const MAX_ROWS: usize = 10;

pub struct Detail {
    pub pane: Pane,
    items: Arc<Mutex<Option<Vec<Item>>>>,
    fetched: Instant,
    /// row rects (relative to the panel) for the current items
    pub rows: Vec<(Rectangle<i32, Logical>, Item)>,
    /// typing a Wi-Fi password for this SSID
    pub password: Option<(String, String)>,
}

impl Detail {
    pub fn new(pane: Pane) -> Self {
        if pane == Pane::Bluetooth && std::env::var_os("WAYHOE_DRY_RUN").is_none() {
            // find nearby devices while the pane is open
            let _ = std::process::Command::new("bluetoothctl").args(["--timeout", "10", "scan", "on"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
        }
        let d = Detail { pane, items: Default::default(), fetched: Instant::now() - Duration::from_secs(60), rows: vec![], password: None };
        d.refresh();
        d
    }

    fn refresh(&self) {
        let (items, pane) = (self.items.clone(), self.pane);
        std::thread::spawn(move || {
            let v = fetch(pane);
            *items.lock().unwrap() = Some(v);
        });
    }

    /// Re-reads the list every few seconds while visible.
    pub fn tick(&mut self) {
        if self.fetched.elapsed() > Duration::from_secs(4) {
            self.fetched = Instant::now();
            self.refresh();
        }
    }

    pub fn items(&self) -> Option<Vec<Item>> {
        self.items.lock().unwrap().clone()
    }

    pub fn height(&self) -> i32 {
        let n = self.items().map(|v| v.len()).unwrap_or(1).clamp(1, MAX_ROWS) as i32;
        let sections = if self.pane == Pane::Sound { 2 } else { 0 };
        HEADER + (n + sections) * ROW + if self.password.is_some() { 52 } else { 0 } + 12
    }

    pub fn toggle_rect(&self, panel: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        Rectangle::new((panel.loc.x + panel.size.w - 62, panel.loc.y + 12).into(), (46, 26).into())
    }

    pub fn back_rect(&self, panel: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        Rectangle::new(panel.loc, (120, HEADER).into())
    }

    /// Click on a row: run the matching tool.
    pub fn click_row(&mut self, item: &Item, poller: &StatusPoller) {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        match self.pane {
            Pane::Wifi if item.section == 1 => {
                let verb = if item.active { "down" } else { "up" };
                poller.exec(s(&["nmcli", "con", verb, "id", &item.id]));
            }
            Pane::Wifi if item.active => {}
            Pane::Wifi if item.known => poller.exec(s(&["nmcli", "con", "up", "id", &item.id])),
            Pane::Wifi if item.secure => self.password = Some((item.id.clone(), String::new())),
            Pane::Wifi => poller.exec(s(&["nmcli", "dev", "wifi", "connect", &item.id])),
            Pane::Bluetooth if item.active => poller.exec(s(&["bluetoothctl", "disconnect", &item.id])),
            Pane::Bluetooth if item.secure => poller.exec(s(&["bluetoothctl", "connect", &item.id])),
            Pane::Bluetooth => poller.exec_seq(["pair", "trust", "connect"].iter().map(|c| s(&["bluetoothctl", c, &item.id])).collect()),
            Pane::Sound => {
                let verb = if item.section == 0 { "set-default-sink" } else { "set-default-source" };
                poller.exec(s(&["pactl", verb, &item.id]));
            }
        }
        self.fetched = Instant::now() - Duration::from_secs(3);
    }

    /// Password entry keys.
    pub fn key(&mut self, sym: u32, text: Option<String>, poller: &StatusPoller) {
        use smithay::input::keyboard::keysyms as k;
        let Some((ssid, pw)) = &mut self.password else { return };
        match sym {
            k::KEY_Escape => self.password = None,
            k::KEY_BackSpace => {
                pw.pop();
            }
            k::KEY_Return | k::KEY_KP_Enter => {
                // the password goes through stdin, never the command line
                poller.exec_stdin(vec!["nmcli".into(), "--ask".into(), "dev".into(), "wifi".into(), "connect".into(), ssid.clone()], format!("{pw}\n"));
                self.password = None;
            }
            _ => {
                if let Some(t) = text.filter(|t| !t.is_empty() && t.chars().all(|c| !c.is_control())) {
                    pw.push_str(&t);
                }
            }
        }
    }

    /// Draws the pane into `p` (panel-relative) and records row rects.
    pub fn draw(&mut self, p: &mut Pixmap, res: &Resources, theme: Theme, w: f32, on: Option<bool>, origin: Point<i32, Logical>) {
        let f = &res.fonts;
        let (fg, sub) = (theme.label(), theme.secondary());
        // header: ‹ Title ............ [toggle]
        line(p, 18.0, 17.0, 12.0, 24.0, 2.0, sub);
        line(p, 12.0, 24.0, 18.0, 31.0, 2.0, sub);
        let title = match self.pane {
            Pane::Wifi => "Wi-Fi",
            Pane::Bluetooth => "Bluetooth",
            Pane::Sound => "Sound",
        };
        f.draw(p, title, 28.0, 30.0, 15.0, Weight::Bold, fg);
        if let Some(on) = on {
            let (tx, ty) = (w - 62.0, 12.0);
            fill_rrect(p, tx, ty, 46.0, 26.0, 13.0, if on { theme.accent() } else { theme.separator() });
            fill_circle(p, if on { tx + 33.0 } else { tx + 13.0 }, ty + 13.0, 11.0, Rgba::hex(0xffffff, 1.0));
        }
        fill_rrect(p, 12.0, HEADER as f32 - 1.0, w - 24.0, 1.0, 0.0, theme.separator());
        let mut y = HEADER as f32;
        if let Some((ssid, pw)) = &self.password {
            f.draw(p, &f.ellipsize(&format!("Password for “{ssid}”"), 12.0, Weight::Medium, w - 32.0), 16.0, y + 16.0, 12.0, Weight::Medium, sub);
            fill_rrect(p, 14.0, y + 22.0, w - 28.0, 24.0, 7.0, theme.tile());
            let dots: String = "•".repeat(pw.chars().count());
            let tw = f.draw(p, &dots, 22.0, y + 39.0, 13.0, Weight::Regular, fg);
            fill_rrect(p, 22.0 + tw + 1.0, y + 27.0, 1.5, 15.0, 0.0, theme.accent());
            y += 52.0;
        }
        self.rows.clear();
        let Some(items) = self.items() else {
            f.draw(p, "Searching…", 16.0, y + 23.0, 13.0, Weight::Regular, sub);
            return;
        };
        if items.is_empty() {
            let msg = match self.pane {
                Pane::Wifi => "No networks",
                Pane::Bluetooth => "No devices",
                Pane::Sound => "No sound devices",
            };
            f.draw(p, msg, 16.0, y + 23.0, 13.0, Weight::Regular, sub);
            return;
        }
        let mut section = None;
        for it in items.iter().take(MAX_ROWS) {
            if self.pane == Pane::Sound && section != Some(it.section) {
                section = Some(it.section);
                f.draw(p, if it.section == 0 { "Output" } else { "Input" }, 16.0, y + 24.0, 12.0, Weight::Semibold, sub);
                y += ROW as f32;
            }
            // icon disc: filled accent when active
            let (cx, cy) = (30.0, y + ROW as f32 / 2.0);
            fill_circle(p, cx, cy, 12.0, if it.active { theme.accent() } else { theme.separator() });
            let gc = if it.active { Rgba::hex(0xffffff, 1.0) } else { fg };
            match (self.pane, it.section) {
                (Pane::Wifi, 0) => {
                    // signal bars
                    let bars = 1 + (it.signal as usize * 3 / 101);
                    for b in 0..3 {
                        let h = 4.0 + b as f32 * 3.0;
                        let a = if b < bars { 1.0 } else { 0.3 };
                        fill_rrect(p, cx - 6.0 + b as f32 * 4.5, cy + 5.0 - h, 3.0, h, 1.0, Rgba(gc.0, gc.1, gc.2, gc.3 * a));
                    }
                }
                (Pane::Wifi, _) => fill_rrect(p, cx - 6.0, cy - 4.0, 12.0, 8.0, 2.0, gc),
                (Pane::Bluetooth, _) => {
                    line(p, cx - 3.0, cy - 3.0, cx + 3.0, cy + 3.0, 1.4, gc);
                    line(p, cx + 3.0, cy + 3.0, cx, cy + 6.0, 1.4, gc);
                    line(p, cx, cy + 6.0, cx, cy - 6.0, 1.4, gc);
                    line(p, cx, cy - 6.0, cx + 3.0, cy - 3.0, 1.4, gc);
                    line(p, cx + 3.0, cy - 3.0, cx - 3.0, cy + 3.0, 1.4, gc);
                }
                (Pane::Sound, 0) => {
                    fill_rrect(p, cx - 5.0, cy - 2.5, 4.0, 5.0, 1.0, gc);
                    line(p, cx - 1.0, cy - 2.5, cx + 3.0, cy - 6.0, 1.5, gc);
                    line(p, cx - 1.0, cy + 2.5, cx + 3.0, cy + 6.0, 1.5, gc);
                    line(p, cx + 3.0, cy - 6.0, cx + 3.0, cy + 6.0, 1.5, gc);
                }
                (Pane::Sound, _) => {
                    fill_rrect(p, cx - 2.5, cy - 7.0, 5.0, 9.0, 2.5, gc);
                    line(p, cx, cy + 3.0, cx, cy + 6.5, 1.4, gc);
                }
            }
            let state = match self.pane {
                Pane::Bluetooth if it.active => "Connected",
                Pane::Bluetooth if it.secure => "Not Connected",
                Pane::Bluetooth => "Pair",
                Pane::Wifi if it.section == 1 && it.active => "Connected",
                Pane::Wifi if it.section == 1 => "Wired",
                _ => "",
            };
            let sw = if state.is_empty() { 0.0 } else { f.width(state, 11.0, Weight::Regular) + 10.0 };
            let lw = w - 54.0 - 16.0 - sw - if it.secure && self.pane == Pane::Wifi { 18.0 } else { 0.0 };
            f.draw(p, &f.ellipsize(&it.label, 13.0, Weight::Medium, lw), 50.0, cy + 4.5, 13.0, Weight::Medium, fg);
            if !state.is_empty() {
                f.draw(p, state, w - 16.0 - sw + 10.0, cy + 4.0, 11.0, Weight::Regular, sub);
            }
            if it.secure && self.pane == Pane::Wifi {
                // padlock
                let lx = w - 26.0;
                fill_rrect(p, lx - 4.5, cy - 1.0, 9.0, 7.0, 1.5, sub);
                super::draw::stroke_rrect(p, lx - 3.0, cy - 6.0, 6.0, 8.0, 3.0, 1.4, sub);
            }
            let r = Rectangle::new((origin.x + 6, origin.y + (y as i32)).into(), (w as i32 - 12, ROW).into());
            self.rows.push((r, it.clone()));
            y += ROW as f32;
        }
    }
}

