//! Control socket: `$XDG_RUNTIME_DIR/wayhoe-<display>.sock`, one text command
//! per connection, one text reply. `wayhoe msg <command...>` is the client.
use smithay::reexports::calloop::channel::{self, Sender};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    sync::mpsc,
};

pub const HELP: &str =
    "commands: reload | theme light|dark|toggle | lock | screenshot [full|region] [clip] |
          spotlight | apps | mission-control | workspace N | volume up|down|mute |
          brightness up|down | notify TITLE [BODY] | windows | quit | version";

pub struct Request {
    pub line: String,
    pub reply: mpsc::Sender<String>,
}

pub fn socket_path(display: &str) -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join(format!("wayhoe-{display}.sock"))
}

/// Accepts connections on a thread and forwards each command to the event loop.
pub fn start(path: PathBuf) -> std::io::Result<channel::Channel<Request>> {
    // a stale socket from a crashed run would block bind
    if UnixStream::connect(&path).is_err() {
        let _ = std::fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path)?;
    let (tx, rx) = channel::channel::<Request>();
    std::thread::Builder::new()
        .name("wayhoe-ipc".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let tx: Sender<Request> = tx.clone();
                std::thread::spawn(move || serve(stream, tx));
            }
        })?;
    Ok(rx)
}

fn serve(stream: UnixStream, tx: Sender<Request>) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let mut line = String::new();
    if BufReader::new(&stream).read_line(&mut line).is_err() {
        return;
    }
    let (rtx, rrx) = mpsc::channel();
    if tx
        .send(Request {
            line: line.trim().to_string(),
            reply: rtx,
        })
        .is_err()
    {
        return;
    }
    let answer = rrx
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| "error: timeout".into());
    let mut w = &stream;
    let _ = writeln!(w, "{answer}");
}

/// `wayhoe msg ...`
pub fn client(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if args.is_empty() {
        println!("{HELP}");
        return Ok(());
    }
    let path = std::env::var_os("WAYHOE_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            socket_path(&std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-1".into()))
        });
    let mut s = UnixStream::connect(&path)
        .map_err(|e| format!("cannot reach Wayhoe at {}: {e}", path.display()))?;
    writeln!(s, "{}", args.join(" "))?;
    let mut out = String::new();
    BufReader::new(&s).read_line(&mut out)?;
    let out = out.trim_end();
    if let Some(err) = out.strip_prefix("error: ") {
        return Err(err.to_string().into());
    }
    if !out.is_empty() {
        println!("{out}");
    }
    Ok(())
}
