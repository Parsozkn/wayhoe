//! org.freedesktop.Notifications server. Only claims the name if nobody else
//! owns it, so it never takes over another desktop's notification daemon.
use crate::shell::notifications::Notification;
use smithay::reexports::calloop::channel::Sender;
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};
use zbus::{fdo::RequestNameFlags, interface, zvariant::OwnedValue};

pub enum Msg {
    Notify(Notification),
    Close(u32),
}

struct Server {
    tx: Sender<Msg>,
    next: AtomicU32,
}

/// Drops markup tags and decodes the few entities the spec allows.
fn strip_markup(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

#[interface(name = "org.freedesktop.Notifications")]
impl Server {
    fn get_capabilities(&self) -> Vec<String> {
        ["body", "actions", "persistence", "icon-static"]
            .map(String::from)
            .to_vec()
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            self.next.fetch_add(1, Ordering::Relaxed)
        };
        let urgency = hints
            .get("urgency")
            .and_then(|v| u8::try_from(v.try_clone().ok()?).ok())
            .unwrap_or(1);
        let entry = hints
            .get("desktop-entry")
            .and_then(|v| String::try_from(v.try_clone().ok()?).ok());
        let icon = if !app_icon.is_empty() {
            app_icon
        } else {
            entry.unwrap_or_else(|| app_name.to_lowercase())
        };
        let expire = match (urgency, expire_timeout) {
            (2, _) => None,
            (_, 0) => None,
            (_, t) if t > 0 => Some(Duration::from_millis(t as u64)),
            _ => Some(Duration::from_secs(5)),
        };
        let n = Notification {
            id,
            app_name,
            app_icon: icon.trim_start_matches("file://").to_string(),
            summary: strip_markup(&summary),
            body: strip_markup(&body),
            has_default_action: actions.chunks(2).any(|a| a[0] == "default"),
            expire,
            created: Instant::now(),
            wall: chrono::Local::now(),
            actions: actions
                .chunks(2)
                .filter(|a| a.len() == 2 && a[0] != "default")
                .map(|a| (a[0].clone(), a[1].clone()))
                .collect(),
        };
        let _ = self.tx.send(Msg::Notify(n));
        id
    }

    fn close_notification(&self, id: u32) {
        let _ = self.tx.send(Msg::Close(id));
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "Wayhoe".into(),
            "Wayhoe".into(),
            env!("CARGO_PKG_VERSION").into(),
            "1.2".into(),
        )
    }
}

pub fn start(tx: Sender<Msg>) -> Option<zbus::blocking::Connection> {
    let conn = zbus::blocking::connection::Builder::session()
        .ok()?
        .serve_at(
            "/org/freedesktop/Notifications",
            Server {
                tx,
                next: AtomicU32::new(1),
            },
        )
        .ok()?
        .build()
        .map_err(|e| tracing::warn!("no session bus: {e}"))
        .ok()?;
    match conn.request_name_with_flags(
        "org.freedesktop.Notifications",
        RequestNameFlags::DoNotQueue.into(),
    ) {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner)
        | Ok(zbus::fdo::RequestNameReply::AlreadyOwner) => {
            tracing::info!("notification server running");
            Some(conn)
        }
        other => {
            tracing::info!(
                "another notification daemon is running ({other:?}); Wayhoe banners disabled"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn markup() {
        assert_eq!(
            super::strip_markup("<b>Hi</b> &amp; <a href=\"x\">you</a>"),
            "Hi & you"
        );
    }
}
