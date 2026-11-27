//! Global menu: apps' own menus in the menu bar.
//! Qt/KDE apps tell us where their DBusMenu lives through the
//! org_kde_kwin_appmenu protocol; we read it with com.canonical.dbusmenu
//! (GetLayout) on a background thread and send clicks back with Event.
//! In a real session we also own com.canonical.AppMenu.Registrar, which is
//! what makes Qt's platform theme export its menus at all.
use smithay::reexports::wayland_server::{
    self, protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[allow(non_upper_case_globals, non_camel_case_types, unused, clippy::all)]
pub mod protocol {
    use smithay::reexports::wayland_server;
    use smithay::reexports::wayland_server::protocol::*;
    pub mod __interfaces {
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("resources/protocols/appmenu.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("resources/protocols/appmenu.xml");
}

use protocol::{org_kde_kwin_appmenu::OrgKdeKwinAppmenu, org_kde_kwin_appmenu_manager::OrgKdeKwinAppmenuManager};

use crate::Wayhoe;

/// (D-Bus service, object path)
pub type Address = (String, String);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub shortcut: String,
    /// Some(checked) for check/radio items
    pub toggle: Option<bool>,
    /// a submenu (its children may only arrive after AboutToShow)
    pub submenu: bool,
    pub children: Vec<Node>,
}

/// Menus per surface, and the last layout read for each address.
#[derive(Default)]
pub struct AppMenus {
    pub by_surface: HashMap<wayland_server::backend::ObjectId, Address>,
    pub layouts: Arc<Mutex<HashMap<Address, Vec<Node>>>>,
}

/// Set by the D-Bus threads when a layout arrived; the main loop redraws.
pub static FRESH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static SIGNAL: std::sync::OnceLock<smithay::reexports::calloop::LoopSignal> = std::sync::OnceLock::new();

/// Wake the compositor from a background thread (it redraws on the next turn).
pub fn poke() {
    FRESH.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(s) = SIGNAL.get() {
        s.wakeup();
    }
}

fn store(layouts: &Mutex<HashMap<Address, Vec<Node>>>, addr: Address, nodes: Vec<Node>) {
    layouts.lock().unwrap().insert(addr, nodes);
    FRESH.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(s) = SIGNAL.get() {
        s.wakeup();
    }
}

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<Wayhoe, OrgKdeKwinAppmenuManager, _>(2, ());
}

impl GlobalDispatch<OrgKdeKwinAppmenuManager, ()> for Wayhoe {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, resource: New<OrgKdeKwinAppmenuManager>, _: &(), data_init: &mut DataInit<'_, Self>) {
        data_init.init(resource, ());
    }
}

impl Dispatch<OrgKdeKwinAppmenuManager, ()> for Wayhoe {
    fn request(_: &mut Self, _: &Client, _: &OrgKdeKwinAppmenuManager, request: protocol::org_kde_kwin_appmenu_manager::Request, _: &(), _: &DisplayHandle, data_init: &mut DataInit<'_, Self>) {
        if let protocol::org_kde_kwin_appmenu_manager::Request::Create { id, surface } = request {
            data_init.init(id, surface);
        }
    }
}

impl Dispatch<OrgKdeKwinAppmenu, WlSurface> for Wayhoe {
    fn request(state: &mut Self, _: &Client, _: &OrgKdeKwinAppmenu, request: protocol::org_kde_kwin_appmenu::Request, surface: &WlSurface, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        match request {
            protocol::org_kde_kwin_appmenu::Request::SetAddress { service_name, object_path } => {
                tracing::debug!("app menu for {:?}: {service_name} {object_path}", surface.id());
                let addr = (service_name, object_path);
                state.appmenus.by_surface.insert(surface.id(), addr.clone());
                fetch(state.appmenus.layouts.clone(), addr);
            }
            protocol::org_kde_kwin_appmenu::Request::Release => {
                state.appmenus.by_surface.remove(&surface.id());
            }
        }
    }
}

/// "_File" / "&File" mnemonics -> "File".
pub fn clean_label(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' || c == '&' {
            if chars.peek() == Some(&c) {
                out.push(c);
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// [["Control","Shift","S"]] -> "⌃⇧S"
pub fn shortcut_text(keys: &[Vec<String>]) -> String {
    keys.first()
        .map(|combo| {
            combo
                .iter()
                .map(|k| match k.as_str() {
                    "Control" => "⌃".to_string(),
                    "Shift" => "⇧".into(),
                    "Alt" => "⌥".into(),
                    "Super" => "⌘".into(),
                    k => k.to_uppercase(),
                })
                .collect()
        })
        .unwrap_or_default()
}

use zbus::zvariant::{OwnedValue, Value};

fn node_from(v: &Value) -> Option<Node> {
    let v = match v {
        Value::Value(inner) => inner.as_ref(),
        v => v,
    };
    let Value::Structure(s) = v else { return None };
    let f = s.fields();
    let id = match f.first()? {
        Value::I32(i) => *i,
        _ => return None,
    };
    let kids: Vec<&Value> = match f.get(2) {
        Some(Value::Array(a)) => a.iter().collect(),
        _ => vec![],
    };
    let props: HashMap<String, OwnedValue> = match f.get(1)? {
        Value::Dict(d) => d
            .iter()
            .filter_map(|(k, v)| {
                let k = match k {
                    Value::Str(s) => s.to_string(),
                    _ => return None,
                };
                let v = match v {
                    Value::Value(b) => b.as_ref().try_to_owned().ok()?,
                    v => v.try_to_owned().ok()?,
                };
                Some((k, v))
            })
            .collect(),
        _ => HashMap::new(),
    };
    build(id, props, kids)
}

/// (ia{sv}av) as the GetLayout reply's root.
#[derive(serde::Deserialize, zbus::zvariant::Type)]
struct RawItem(i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

fn build(id: i32, props: HashMap<String, OwnedValue>, kids: Vec<&Value>) -> Option<Node> {
    let s = |k: &str| props.get(k).and_then(|v| String::try_from(v.try_clone().ok()?).ok());
    let b = |k: &str| props.get(k).and_then(|v| bool::try_from(v.try_clone().ok()?).ok());
    if std::env::var_os("WAYHOE_MENU_DEBUG").is_some() {
        tracing::debug!("menu node {id}: {:?}", props.iter().map(|(k, v)| format!("{k}={v:?}")).collect::<Vec<_>>());
    }
    if b("visible") == Some(false) {
        return None;
    }
    let shortcut = props
        .get("shortcut")
        .and_then(|v| Vec::<Vec<String>>::try_from(v.try_clone().ok()?).ok())
        .map(|k| shortcut_text(&k))
        .unwrap_or_default();
    let toggle = s("toggle-type").filter(|t| !t.is_empty()).map(|_| props.get("toggle-state").and_then(|v| i32::try_from(v.try_clone().ok()?).ok()) == Some(1));
    let children: Vec<Node> = kids.into_iter().filter_map(node_from).collect();
    Some(Node {
        id,
        label: clean_label(&s("label").unwrap_or_default()),
        enabled: b("enabled").unwrap_or(true),
        separator: s("type").as_deref() == Some("separator"),
        shortcut,
        toggle,
        submenu: s("children-display").as_deref() == Some("submenu") || !children.is_empty(),
        children,
    })
}

fn get_layout(addr: &Address) -> Option<Vec<Node>> {
    let conn = zbus::blocking::Connection::session().ok()?;
    let proxy = zbus::blocking::Proxy::new(&conn, addr.0.as_str(), addr.1.as_str(), "com.canonical.dbusmenu").ok()?;
    let msg = proxy.call_method("GetLayout", &(0i32, -1i32, Vec::<String>::new())).map_err(|e| tracing::debug!("GetLayout call: {e}")).ok()?;
    let body = msg.body();
    let (_rev, root): (u32, RawItem) = body.deserialize().map_err(|e| tracing::debug!("GetLayout: {e}")).ok()?;
    let kids: Vec<&Value> = root.2.iter().map(|v| &**v).collect();
    Some(build(root.0, root.1, kids)?.children)
}

/// Reads `addr`'s layout in the background into `layouts`.
pub fn fetch(layouts: Arc<Mutex<HashMap<Address, Vec<Node>>>>, addr: Address) {
    std::thread::spawn(move || {
        if let Some(nodes) = get_layout(&addr) {
            store(&layouts, addr, nodes);
        }
    });
}

fn find(nodes: &[Node], id: i32) -> Option<&Node> {
    nodes.iter().find_map(|n| if n.id == id { Some(n) } else { find(&n.children, id) })
}

fn submenus(n: &Node, out: &mut Vec<i32>) {
    for c in &n.children {
        if c.submenu {
            out.push(c.id);
            submenus(c, out);
        }
    }
}

/// A top menu is about to open: let the app fill it (and its submenus),
/// then re-read the layout. (GTK menus are complete already.)
pub fn about_to_show(layouts: Arc<Mutex<HashMap<Address, Vec<Node>>>>, addr: Address, id: i32) {
    if addr.0.starts_with("gtk:") {
        return;
    }
    std::thread::spawn(move || {
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        let show = |id: i32| {
            let _ = conn.call_method(Some(addr.0.as_str()), addr.1.as_str(), Some("com.canonical.dbusmenu"), "AboutToShow", &(id,));
        };
        show(id);
        let Some(nodes) = get_layout(&addr) else { return };
        let mut subs = vec![];
        if let Some(n) = find(&nodes, id) {
            submenus(n, &mut subs);
        }
        tracing::debug!("about_to_show {id}: top={} kids={:?} subs={}", nodes.len(), find(&nodes, id).map(|n| n.children.len()), subs.len());
        let nodes = if subs.is_empty() {
            nodes
        } else {
            subs.iter().for_each(|&s| show(s));
            get_layout(&addr).unwrap_or(nodes)
        };
        store(&layouts, addr, nodes);
    });
}

/// The user picked menu item `id`.
pub fn activate(addr: Address, id: i32) {
    if crate::gtkmenu::activate(&addr, id) {
        return;
    }
    std::thread::spawn(move || {
        if let Ok(conn) = zbus::blocking::Connection::session() {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0);
            let _ = conn.call_method(Some(addr.0.as_str()), addr.1.as_str(), Some("com.canonical.dbusmenu"), "Event", &(id, "clicked", Value::from(0i32), t));
        }
    });
}

struct Registrar {
    windows: Mutex<HashMap<u32, (String, zbus::zvariant::OwnedObjectPath)>>,
}

#[zbus::interface(name = "com.canonical.AppMenu.Registrar")]
impl Registrar {
    fn register_window(&self, #[zbus(header)] hdr: zbus::message::Header<'_>, window_id: u32, menu_object_path: zbus::zvariant::OwnedObjectPath) {
        let sender = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
        self.windows.lock().unwrap().insert(window_id, (sender, menu_object_path));
    }
    fn unregister_window(&self, window_id: u32) {
        self.windows.lock().unwrap().remove(&window_id);
    }
    fn get_menu_for_window(&self, window_id: u32) -> (String, zbus::zvariant::OwnedObjectPath) {
        self.windows.lock().unwrap().get(&window_id).cloned().unwrap_or_else(|| (String::new(), zbus::zvariant::OwnedObjectPath::try_from("/").unwrap()))
    }
}

/// Owns the registrar name (never replaces an existing owner).
pub fn start_registrar() -> Option<zbus::blocking::Connection> {
    let conn = zbus::blocking::connection::Builder::session().ok()?.serve_at("/com/canonical/AppMenu/Registrar", Registrar { windows: Default::default() }).ok()?.build().ok()?;
    match conn.request_name_with_flags("com.canonical.AppMenu.Registrar", zbus::fdo::RequestNameFlags::DoNotQueue.into()) {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner) => {
            tracing::info!("app menu registrar running");
            Some(conn)
        }
        other => {
            tracing::info!("app menu registrar not started: {other:?}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_shortcuts() {
        assert_eq!(clean_label("_File"), "File");
        assert_eq!(clean_label("&Save && Quit"), "Save & Quit");
        assert_eq!(clean_label("Open__Recent"), "Open_Recent");
        assert_eq!(shortcut_text(&[vec!["Control".into(), "Shift".into(), "s".into()]]), "⌃⇧S");
    }

    #[test]
    fn layout_tree() {
        use zbus::zvariant::{Array, Dict, Signature, StructureBuilder};
        let item = |id: i32, label: &str, kids: Vec<Value<'static>>| -> Value<'static> {
            let mut d = Dict::new(&Signature::Str, &Signature::Variant);
            d.append(Value::from("label"), Value::Value(Box::new(Value::from(label.to_string())))).unwrap();
            let mut a = Array::new(&Signature::Variant);
            for k in kids {
                a.append(Value::Value(Box::new(k))).unwrap();
            }
            Value::Structure(StructureBuilder::new().add_field(id).append_field(Value::Dict(d)).append_field(Value::Array(a)).build().unwrap())
        };
        let root = item(0, "", vec![item(1, "_File", vec![item(2, "&Open", vec![])]), item(3, "_Edit", vec![])]);
        let n = node_from(&root).unwrap();
        assert_eq!(n.children.len(), 2);
        assert_eq!(n.children[0].label, "File");
        assert_eq!(n.children[0].children[0].label, "Open");
        assert_eq!(n.children[1].id, 3);
    }
}
