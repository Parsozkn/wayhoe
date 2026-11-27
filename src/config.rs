use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// `~/.config/wayhoe/config.toml`. Every field is optional.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    /// "light" or "dark"
    pub theme: String,
    /// Path to an image; empty = built-in generated wallpaper.
    pub wallpaper: String,
    /// Desktop file ids (without .desktop) pinned to the Dock.
    pub dock: Vec<String>,
    pub dock_icon_size: f32,
    pub dock_magnification: f32,
    pub keyboard_layout: String,
    pub keyboard_variant: String,
    pub keyboard_options: String,
    pub icon_theme: String,
    pub cursor_theme: String,
    pub cursor_size: u32,
    pub corner_radius: f32,
    /// Command for Super+Return.
    pub terminal: String,
    /// Commands run once at startup.
    pub autostart: Vec<String>,
    pub natural_scroll: bool,
    pub tap_to_click: bool,
    /// 24h clock in the menu bar.
    pub clock_24h: bool,
    /// minutes without input before the screen locks and blanks; 0 = never
    pub idle_minutes: u32,
    pub outputs: Vec<OutputConfig>,
    /// desktop widgets, left to right: "clock", "calendar", "system"
    pub widgets: Vec<String>,
    /// for Spotlight's "Ask Claude"; ANTHROPIC_API_KEY wins if set
    pub claude_api_key: String,
    /// actions for screen corners (any `wayhoe msg` command, empty = off)
    pub hot_corners: HotCorners,
    pub notification_sound: bool,
    /// shake the mouse to make the pointer big for a moment
    pub shake_to_find: bool,
    /// accessibility: opaque panels instead of glass
    pub reduce_transparency: bool,
    /// place name for the Weather widget (sent to Open-Meteo); empty = off
    pub weather_location: String,
    /// .ics files for the Up Next widget
    pub calendars: Vec<String>,
    /// Do Not Disturb every day from this hour until dnd_to (-1 = off)
    pub dnd_from: i32,
    pub dnd_to: i32,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct HotCorners {
    pub top_left: String,
    pub top_right: String,
    pub bottom_left: String,
    pub bottom_right: String,
}

impl Default for HotCorners {
    fn default() -> Self {
        HotCorners { top_left: "mission-control".into(), top_right: String::new(), bottom_left: String::new(), bottom_right: "apps".into() }
    }
}

/// `[[outputs]]` entries, matched by connector name (e.g. "DP-1").
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct OutputConfig {
    pub name: String,
    /// "1920x1080" or "1920x1080@144"; empty = preferred size, highest refresh
    pub mode: String,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub enabled: bool,
    /// HiDPI: 1.0, 1.25, 1.5, 2.0 ...
    pub scale: Option<f64>,
}

impl Default for OutputConfig {
    fn default() -> Self {
        OutputConfig {
            name: String::new(),
            mode: String::new(),
            x: None,
            y: None,
            enabled: true,
            scale: None,
        }
    }
}

impl OutputConfig {
    /// (w, h, refresh) parsed from `mode`.
    pub fn parse_mode(&self) -> Option<(u16, u16, Option<u32>)> {
        let (size, hz) = match self.mode.split_once('@') {
            Some((s, r)) => (s, r.trim().parse::<f32>().ok().map(|r| r.round() as u32)),
            None => (self.mode.as_str(), None),
        };
        let (w, h) = size.trim().split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?, hz))
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: "light".into(),
            wallpaper: String::new(),
            dock: [
                "org.kde.dolphin",
                "firefox",
                "brave-browser",
                "org.kde.konsole",
                "code-oss",
                "org.telegram.desktop",
                "discord",
                "steam",
                "vlc",
                "wayhoe-settings",
            ]
            .map(String::from)
            .to_vec(),
            dock_icon_size: 52.0,
            dock_magnification: 1.6,
            keyboard_layout: "tr".into(),
            keyboard_variant: String::new(),
            keyboard_options: String::new(),
            icon_theme: "WhiteSur".into(),
            cursor_theme: "WhiteSur-cursors".into(),
            cursor_size: 24,
            corner_radius: 16.0,
            terminal: "konsole".into(),
            autostart: vec![],
            natural_scroll: true,
            tap_to_click: true,
            clock_24h: true,
            idle_minutes: 10,
            outputs: vec![],
            widgets: vec!["clock".into(), "calendar".into()],
            claude_api_key: String::new(),
            hot_corners: HotCorners::default(),
            notification_sound: true,
            shake_to_find: true,
            reduce_transparency: false,
            weather_location: String::new(),
            calendars: vec![],
            dnd_from: -1,
            dnd_to: 7,
        }
    }
}

pub fn config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("wayhoe/config.toml")
}

impl Config {
    /// Configured scale for an output name (1.0 when unset).
    pub fn output_scale(&self, name: &str) -> f64 {
        self.outputs.iter().find(|o| o.name == name).and_then(|o| o.scale).filter(|s| (0.5..=4.0).contains(s)).unwrap_or(1.0)
    }

    pub fn load() -> Self {
        let path = config_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|err| {
                tracing::error!("{}: {err}; using defaults", path.display());
                Config::default()
            }),
            Err(_) => Config::default(),
        }
    }

    /// "dark", or "auto" after sunset (19:00-07:00).
    pub fn dark(&self) -> bool {
        if self.theme.eq_ignore_ascii_case("auto") {
            use chrono::Timelike;
            let h = chrono::Local::now().hour();
            return !(7..19).contains(&h);
        }
        self.theme.eq_ignore_ascii_case("dark")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn partial_config_keeps_defaults() {
        let c: super::Config = toml::from_str("theme = \"dark\"\ndock = [\"firefox\"]").unwrap();
        assert!(c.dark());
        assert_eq!(c.dock, vec!["firefox"]);
        assert_eq!(c.keyboard_layout, "tr");
    }

    #[test]
    fn output_modes() {
        let c: super::Config =
            toml::from_str("[[outputs]]\nname = \"DP-1\"\nmode = \"2560x1440@143.9\"").unwrap();
        assert_eq!(c.outputs[0].parse_mode(), Some((2560, 1440, Some(144))));
        assert!(c.outputs[0].enabled);
    }
}

/// Sets one top-level key in the config file, keeping the others
/// (comments are not preserved). Skipped under WAYHOE_DRY_RUN.
pub fn save_key(key: &str, value: toml::Value) {
    if std::env::var_os("WAYHOE_DRY_RUN").is_some() {
        tracing::info!("dry run: config {key} = {value}");
        return;
    }
    let path = config_path();
    let mut table: toml::Table = std::fs::read_to_string(&path).ok().and_then(|t| t.parse().ok()).unwrap_or_default();
    table.insert(key.to_string(), value);
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match toml::to_string_pretty(&table) {
        Ok(text) => {
            if let Err(e) = std::fs::write(&path, text) {
                tracing::warn!("cannot write {}: {e}", path.display());
            }
        }
        Err(e) => tracing::warn!("config: {e}"),
    }
}
