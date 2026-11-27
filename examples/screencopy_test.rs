//! Test client: grabs one frame through wlr-screencopy and writes it as PNG.
//! Usage: cargo run --example screencopy_test -- out.png
use std::{io::Write, os::fd::AsFd};
use wayland_client::{
    protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool},
    Connection, Dispatch, QueueHandle,
};
use wayland_protocols_wlr::screencopy::v1::client::{zwlr_screencopy_frame_v1 as frame, zwlr_screencopy_manager_v1 as mgr};

#[derive(Default)]
struct S {
    shm: Option<wl_shm::WlShm>,
    output: Option<wl_output::WlOutput>,
    manager: Option<mgr::ZwlrScreencopyManagerV1>,
    fmt: Option<(u32, u32, u32)>,
    done: Option<bool>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for S {
    fn event(s: &mut Self, r: &wl_registry::WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = e {
            match interface.as_str() {
                "wl_shm" => s.shm = Some(r.bind(name, 1, qh, ())),
                "wl_output" if s.output.is_none() => s.output = Some(r.bind(name, 1, qh, ())),
                "zwlr_screencopy_manager_v1" => s.manager = Some(r.bind(name, version.min(3), qh, ())),
                _ => {}
            }
        }
    }
}
impl Dispatch<frame::ZwlrScreencopyFrameV1, ()> for S {
    fn event(s: &mut Self, _: &frame::ZwlrScreencopyFrameV1, e: frame::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            frame::Event::Buffer { width, height, stride, .. } => s.fmt = Some((width, height, stride)),
            frame::Event::Ready { .. } => s.done = Some(true),
            frame::Event::Failed => s.done = Some(false),
            _ => {}
        }
    }
}
macro_rules! ignore { ($($t:ty),*) => { $(impl Dispatch<$t, ()> for S { fn event(_: &mut Self, _: &$t, _: <$t as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {} })* } }
ignore!(wl_shm::WlShm, wl_output::WlOutput, mgr::ZwlrScreencopyManagerV1, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer);

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "shot.png".into());
    let conn = Connection::connect_to_env().expect("no wayland");
    let mut q = conn.new_event_queue();
    let qh = q.handle();
    conn.display().get_registry(&qh, ());
    let mut s = S::default();
    q.roundtrip(&mut s).unwrap();
    let f = s.manager.as_ref().expect("no screencopy").capture_output(0, s.output.as_ref().unwrap(), &qh, ());
    while s.fmt.is_none() && s.done.is_none() {
        q.blocking_dispatch(&mut s).unwrap();
    }
    let (w, h, stride) = s.fmt.expect("capture refused");
    let size = (stride * h) as usize;
    let mut file = tempfile();
    file.write_all(&vec![0u8; size]).unwrap();
    let pool = s.shm.as_ref().unwrap().create_pool(file.as_fd(), size as i32, &qh, ());
    let buf = pool.create_buffer(0, w as i32, h as i32, stride as i32, wl_shm::Format::Argb8888, &qh, ());
    f.copy(&buf);
    while s.done.is_none() {
        q.blocking_dispatch(&mut s).unwrap();
    }
    assert_eq!(s.done, Some(true), "frame failed");
    let data = std::fs::read(format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&file))).unwrap();
    let rgba: Vec<u8> = data.chunks(4).flat_map(|p| [p[2], p[1], p[0], 255]).collect();
    image::save_buffer(&out, &rgba, w, h, image::ColorType::Rgba8).unwrap();
    println!("saved {w}x{h} to {out}");
}

fn tempfile() -> std::fs::File {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap();
    let p = format!("{dir}/wayhoe-sc-test-{}", std::process::id());
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&p).unwrap();
    let _ = std::fs::remove_file(&p);
    f
}
