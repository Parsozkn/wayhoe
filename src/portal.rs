//! xdg-desktop-portal backend (org.freedesktop.impl.portal.desktop.wayhoe):
//! Screenshot and PickColor, served from the compositor's own capture.
//! Other portals (file chooser, ...) fall back to gtk via wayhoe-portals.conf.
use smithay::reexports::calloop::channel::Sender;
use std::{collections::HashMap, path::PathBuf, sync::mpsc, time::Duration};
use zbus::{
    interface,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

pub enum Msg {
    Screenshot {
        interactive: bool,
        reply: mpsc::Sender<Option<PathBuf>>,
    },
}

struct Screenshot {
    tx: Sender<Msg>,
}

impl Screenshot {
    fn capture(&self, interactive: bool) -> Option<PathBuf> {
        let (reply, rx) = mpsc::channel();
        self.tx.send(Msg::Screenshot { interactive, reply }).ok()?;
        // interactive selection waits for the user
        rx.recv_timeout(Duration::from_secs(if interactive { 300 } else { 10 }))
            .ok()
            .flatten()
    }
}

#[interface(name = "org.freedesktop.impl.portal.Screenshot")]
impl Screenshot {
    #[zbus(name = "Screenshot")]
    fn screenshot(
        &self,
        _handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let interactive = options
            .get("interactive")
            .and_then(|v| bool::try_from(v.try_clone().ok()?).ok())
            .unwrap_or(false);
        match self.capture(interactive) {
            Some(path) => {
                let uri = format!("file://{}", path.display());
                let mut res = HashMap::new();
                if let Ok(v) = OwnedValue::try_from(Value::from(uri)) {
                    res.insert("uri".to_string(), v);
                }
                (0, res)
            }
            None => (1, HashMap::new()),
        }
    }

    #[zbus(name = "PickColor")]
    fn pick_color(
        &self,
        _handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        // shortcut: samples the center of a region the user drags; a loupe UI would be nicer
        let Some(path) = self.capture(true) else {
            return (1, HashMap::new());
        };
        let Ok(img) = image::open(&path) else {
            return (2, HashMap::new());
        };
        let _ = std::fs::remove_file(&path);
        let img = img.to_rgb8();
        let p = img.get_pixel(img.width() / 2, img.height() / 2);
        let color = (
            p[0] as f64 / 255.0,
            p[1] as f64 / 255.0,
            p[2] as f64 / 255.0,
        );
        let mut res = HashMap::new();
        if let Ok(v) = OwnedValue::try_from(Value::from(color)) {
            res.insert("color".to_string(), v);
        }
        (0, res)
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
}

/// org.freedesktop.appearance for apps (GTK4/libadwaita, Firefox, Qt):
/// color-scheme follows Wayhoe's light/dark appearance, accent is system blue.
pub struct Settings {
    pub dark: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Settings {
    fn scheme(&self) -> u32 {
        if self.dark.load(std::sync::atomic::Ordering::Relaxed) { 1 } else { 2 }
    }

    fn value(&self, key: &str) -> Option<OwnedValue> {
        let v = match key {
            "color-scheme" => Value::from(self.scheme()),
            "accent-color" => Value::from((0.0f64, 0.478f64, 1.0f64)),
            "contrast" => Value::from(0u32),
            _ => return None,
        };
        OwnedValue::try_from(v).ok()
    }
}

#[interface(name = "org.freedesktop.impl.portal.Settings")]
impl Settings {
    fn read_all(&self, namespaces: Vec<String>) -> HashMap<String, HashMap<String, OwnedValue>> {
        let wanted = |ns: &str| namespaces.is_empty() || namespaces.iter().any(|p| p == ns || p.strip_suffix('*').map(|q| ns.starts_with(q)).unwrap_or(false));
        let mut out = HashMap::new();
        if wanted("org.freedesktop.appearance") {
            let keys = ["color-scheme", "accent-color", "contrast"];
            out.insert("org.freedesktop.appearance".to_string(), keys.iter().filter_map(|k| Some((k.to_string(), self.value(k)?))).collect());
        }
        out
    }

    fn read(&self, namespace: String, key: String) -> zbus::fdo::Result<OwnedValue> {
        if namespace != "org.freedesktop.appearance" {
            return Err(zbus::fdo::Error::Failed("unknown namespace".into()));
        }
        self.value(&key).ok_or_else(|| zbus::fdo::Error::Failed("unknown key".into()))
    }

    #[zbus(property, name = "version")]
    fn settings_version(&self) -> u32 {
        2
    }
}

pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

/// Tell apps the appearance changed.
pub fn emit_color_scheme(conn: &zbus::blocking::Connection, dark: bool) {
    let v = Value::from(if dark { 1u32 } else { 2u32 });
    let _ = conn.emit_signal(None::<&str>, PORTAL_PATH, "org.freedesktop.impl.portal.Settings", "SettingChanged", &("org.freedesktop.appearance", "color-scheme", v));
}

pub fn start(tx: Sender<Msg>, dark: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Option<zbus::blocking::Connection> {
    zbus::blocking::connection::Builder::session()
        .ok()?
        .serve_at(PORTAL_PATH, Screenshot { tx })
        .ok()?
        .serve_at(PORTAL_PATH, Settings { dark })
        .ok()?
        .name("org.freedesktop.impl.portal.desktop.wayhoe")
        .ok()?
        .build()
        .map_err(|e| tracing::warn!("portal backend not started: {e}"))
        .ok()
}
