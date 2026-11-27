//! Polkit authentication agent. The password is verified by the setuid
//! polkit-agent-helper-1 (cookie on stdin, PAM prompts on stdout).
use smithay::reexports::calloop::channel::Sender;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    sync::mpsc,
};
use zbus::{
    interface,
    zvariant::{OwnedValue, Value},
};

pub enum Msg {
    Begin {
        message: String,
        user: String,
        cookie: String,
        reply: mpsc::Sender<bool>,
    },
    Cancel {
        cookie: String,
    },
}

struct Agent {
    tx: Sender<Msg>,
}

fn user_for_uid(uid: u32) -> Option<String> {
    let text = std::fs::read_to_string("/etc/passwd").ok()?;
    text.lines()
        .find(|l| l.split(':').nth(2).and_then(|u| u.parse::<u32>().ok()) == Some(uid))?
        .split(':')
        .next()
        .map(String::from)
}

#[interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl Agent {
    async fn begin_authentication(
        &self,
        _action_id: String,
        message: String,
        _icon_name: String,
        _details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> zbus::fdo::Result<()> {
        // prefer ourselves, else the first admin identity offered
        let me = crate::shell::lock::current_user();
        let users: Vec<String> = identities
            .iter()
            .filter(|(kind, _)| kind == "unix-user")
            .filter_map(|(_, d)| u32::try_from(d.get("uid")?.try_clone().ok()?).ok())
            .filter_map(user_for_uid)
            .collect();
        let user = users
            .iter()
            .find(|u| **u == me)
            .or(users.first())
            .cloned()
            .ok_or_else(|| zbus::fdo::Error::Failed("no unix-user identity".into()))?;
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Msg::Begin {
                message,
                user,
                cookie,
                reply,
            })
            .map_err(|_| zbus::fdo::Error::Failed("compositor gone".into()))?;
        // the dialog may stay open for a while; don't block the D-Bus executor
        let ok = blocking::unblock(move || rx.recv().unwrap_or(false)).await;
        if ok {
            Ok(())
        } else {
            Err(zbus::fdo::Error::Failed("Cancelled".into()))
        }
    }

    fn cancel_authentication(&self, cookie: String) {
        let _ = self.tx.send(Msg::Cancel { cookie });
    }
}

/// Registers the agent for this login session (TTY only).
pub fn start(tx: Sender<Msg>) -> Option<zbus::blocking::Connection> {
    let session = std::env::var("XDG_SESSION_ID").ok()?;
    let conn = zbus::blocking::connection::Builder::system()
        .ok()?
        .serve_at("/org/wayhoe/PolicyKit1/AuthenticationAgent", Agent { tx })
        .ok()?
        .build()
        .ok()?;
    let mut subject: HashMap<&str, Value> = HashMap::new();
    subject.insert("session-id", Value::from(session));
    let res = conn.call_method(
        Some("org.freedesktop.PolicyKit1"),
        "/org/freedesktop/PolicyKit1/Authority",
        Some("org.freedesktop.PolicyKit1.Authority"),
        "RegisterAuthenticationAgent",
        &(
            ("unix-session", subject),
            "en_US.UTF-8",
            "/org/wayhoe/PolicyKit1/AuthenticationAgent",
        ),
    );
    match res {
        Ok(_) => {
            tracing::info!("polkit agent registered");
            Some(conn)
        }
        Err(e) => {
            tracing::warn!("polkit agent not registered (another agent running?): {e}");
            None
        }
    }
}

/// Runs the helper once; true if the password was accepted.
pub fn verify(user: &str, cookie: &str, password: &str) -> bool {
    if std::env::var_os("WAYHOE_DRY_RUN").is_some() {
        return false;
    }
    let Ok(mut child) = Command::new("/usr/lib/polkit-1/polkit-agent-helper-1")
        .arg(user)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let mut stdin = child.stdin.take().unwrap();
    let _ = writeln!(stdin, "{cookie}");
    let mut ok = false;
    for line in BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
    {
        if line.starts_with("PAM_PROMPT_ECHO_OFF") || line.starts_with("PAM_PROMPT_ECHO_ON") {
            let _ = writeln!(stdin, "{password}");
        } else if line == "SUCCESS" {
            ok = true;
            break;
        } else if line == "FAILURE" {
            break;
        }
    }
    drop(stdin);
    let _ = child.wait();
    ok
}
