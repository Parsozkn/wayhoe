//! Screenshots: full screen or a dragged region, to a file on the Desktop or
//! to the clipboard. The capture happens in the next render, offscreen,
//! without the cursor.
use crate::{render::WayhoeElement, shell::apps::pixmap_from_rgba, Wayhoe};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::{Element, Kind},
            gles::{GlesRenderer, GlesTexture},
            Bind, ExportMem, Offscreen,
        },
    },
    utils::{Buffer, Logical, Physical, Point, Rectangle, Size, Transform},
};
use std::path::PathBuf;

/// Where a screenshot goes.
#[derive(Clone, Debug)]
pub enum Dest {
    Desktop,
    Clipboard,
    /// xdg-desktop-portal request: reply with the saved file, None if cancelled
    Portal(std::sync::mpsc::Sender<Option<PathBuf>>),
}

#[derive(Clone, Debug)]
pub struct Request {
    pub region: Option<Rectangle<i32, Logical>>,
    pub dest: Dest,
}

/// Region selection in progress.
#[derive(Clone, Debug)]
pub struct Select {
    pub start: Option<Point<f64, Logical>>,
    pub cur: Point<f64, Logical>,
    pub dest: Dest,
}

impl Select {
    pub fn rect(&self) -> Option<Rectangle<i32, Logical>> {
        let s = self.start?;
        let (x0, y0) = (s.x.min(self.cur.x), s.y.min(self.cur.y));
        let (x1, y1) = (s.x.max(self.cur.x), s.y.max(self.cur.y));
        Some(Rectangle::new(
            (x0.round() as i32, y0.round() as i32).into(),
            ((x1 - x0).round() as i32, (y1 - y0).round() as i32).into(),
        ))
    }
}

pub fn desktop_dir() -> PathBuf {
    let out = std::process::Command::new("xdg-user-dir")
        .arg("DESKTOP")
        .output()
        .ok();
    let dir = out
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    dir.filter(|d| d.is_dir())
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()))
}

thread_local! {
    /// one reusable offscreen target: screen sharing captures every frame
    static TARGET: std::cell::RefCell<Option<(Size<i32, Physical>, GlesTexture)>> = const { std::cell::RefCell::new(None) };
    static TARGET_USED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

/// Frees the capture target unless something captured in the last `idle_s` seconds.
pub fn release_target(idle_s: u64) {
    let stale = TARGET_USED.with(|t| t.get().map(|i| i.elapsed().as_secs() >= idle_s).unwrap_or(true));
    if stale {
        TARGET.with(|t| t.borrow_mut().take());
    }
}

/// Renders `elements` (minus the cursor) offscreen and returns RGBA rows.
pub fn render_rgba(r: &mut GlesRenderer, elements: &[WayhoeElement], size: Size<i32, Physical>) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let visible: Vec<&WayhoeElement> = elements.iter().filter(|e| e.kind() != Kind::Cursor).collect();
    render_refs(r, &visible, size)
}

/// Renders exactly `elements` offscreen and returns RGBA rows.
pub fn render_refs(r: &mut GlesRenderer, elements: &[&WayhoeElement], size: Size<i32, Physical>) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    TARGET_USED.with(|t| t.set(Some(std::time::Instant::now())));
    let mut tex = match TARGET.with(|t| t.borrow().as_ref().filter(|(s, _)| *s == size).map(|(_, t)| t.clone())) {
        Some(t) => t,
        None => {
            let t: GlesTexture = r.create_buffer(Fourcc::Abgr8888, Size::<i32, Buffer>::from((size.w, size.h)))?;
            TARGET.with(|c| *c.borrow_mut() = Some((size, t.clone())));
            t
        }
    };
    let mut damage = OutputDamageTracker::new(size, crate::render::render_scale(), Transform::Normal);
    let mut fb = r.bind(&mut tex)?;
    damage.render_output(r, &mut fb, 0, elements, [0.0, 0.0, 0.0, 1.0])?;
    let map = r.copy_framebuffer(&fb, Rectangle::from_size((size.w, size.h).into()), Fourcc::Abgr8888)?;
    Ok(r.map_texture(&map)?.to_vec())
}

fn crop(data: &[u8], w: i32, h: i32, rect: Rectangle<i32, Logical>) -> (Vec<u8>, u32, u32) {
    let x0 = rect.loc.x.clamp(0, w);
    let y0 = rect.loc.y.clamp(0, h);
    let x1 = (rect.loc.x + rect.size.w).clamp(0, w);
    let y1 = (rect.loc.y + rect.size.h).clamp(0, h);
    let mut out = Vec::with_capacity(((x1 - x0) * (y1 - y0) * 4) as usize);
    for y in y0..y1 {
        let row = (y * w * 4) as usize;
        out.extend_from_slice(&data[row + x0 as usize * 4..row + x1 as usize * 4]);
    }
    (out, (x1 - x0) as u32, (y1 - y0) as u32)
}

fn encode_png(rgba: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    let mut buf = std::io::Cursor::new(Vec::new());
    image::write_buffer_with_format(
        &mut buf,
        rgba,
        w,
        h,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .ok()?;
    Some(buf.into_inner())
}

impl Wayhoe {
    /// Called by the backends after building `elements` for the primary output.
    pub fn take_pending_screenshot(
        &mut self,
        r: &mut GlesRenderer,
        elements: &[WayhoeElement],
        size: Size<i32, Physical>,
    ) {
        let Some(req) = self.pending_shot.take() else {
            return;
        };
        // capture buffers are large and short-lived: give them back when done
        struct TrimOnDrop;
        impl Drop for TrimOnDrop {
            fn drop(&mut self) {
                // a one-off screenshot doesn't need to keep the GPU target around
                TARGET.with(|t| t.borrow_mut().take());
                crate::trim_heap();
            }
        }
        let _trim = TrimOnDrop;
        let data = match render_rgba(r, elements, size) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!("screenshot failed: {e}");
                return;
            }
        };
        // regions are logical; the capture is in device pixels
        let s = crate::render::render_scale();
        let rect = req
            .region
            .map(|r| Rectangle::new(((r.loc.x as f64 * s) as i32, (r.loc.y as f64 * s) as i32).into(), ((r.size.w as f64 * s) as i32, (r.size.h as f64 * s) as i32).into()))
            .unwrap_or_else(|| Rectangle::from_size((size.w, size.h).into()));
        let (rgba, w, h) = crop(&data, size.w, size.h, rect);
        if w == 0 || h == 0 {
            return;
        }
        // thumbnail for the floating preview
        let thumb = image::imageops::thumbnail(
            &image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(w, h, &rgba[..]).unwrap(),
            240,
            (240 * h / w).max(1),
        );
        let thumb = pixmap_from_rgba(thumb.as_raw(), thumb.width(), thumb.height());
        let Some(png) = encode_png(&rgba, w, h) else {
            return;
        };
        match req.dest {
            Dest::Clipboard => {
                self.set_clipboard_png(png);
                self.ui.show_shot_preview(thumb, None);
                return;
            }
            Dest::Portal(reply) => {
                let dir = std::env::var_os("XDG_RUNTIME_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir);
                let path = dir.join(format!(
                    "wayhoe-screenshot-{}.png",
                    chrono::Local::now().timestamp_millis()
                ));
                let _ = reply.send(std::fs::write(&path, &png).ok().map(|_| path));
                return;
            }
            Dest::Desktop => {}
        }
        let name = chrono::Local::now()
            .format("Screenshot %Y-%m-%d at %H.%M.%S.png")
            .to_string();
        let path = desktop_dir().join(name);
        match std::fs::write(&path, &png) {
            Ok(()) => {
                tracing::info!("screenshot saved to {}", path.display());
                self.ui.show_shot_preview(thumb, Some(path));
            }
            Err(e) => tracing::warn!("screenshot {}: {e}", path.display()),
        }
    }

    pub fn set_clipboard_png(&mut self, png: Vec<u8>) {
        let dh = self.display_handle.clone();
        let seat = self.seat.clone();
        smithay::wayland::selection::data_device::set_data_device_selection(
            &dh,
            &seat,
            vec!["image/png".into()],
            std::sync::Arc::new(png),
        );
    }

    pub fn screenshot(&mut self, region: bool, dest: Dest) {
        if self.locked() {
            if let Dest::Portal(r) = dest {
                let _ = r.send(None);
            }
            return;
        }
        if region {
            let cur = self.seat.get_pointer().unwrap().current_location();
            self.ui.shot_select = Some(Select {
                start: None,
                cur,
                dest,
            });
            self.ui.menu = None;
            self.ui.cc = None;
        } else {
            self.pending_shot = Some(Request { region: None, dest });
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn crop_rows() {
        // 3x2 image, pixel value = index
        let data: Vec<u8> = (0..6u8).flat_map(|i| [i; 4]).collect();
        let (out, w, h) = super::crop(
            &data,
            3,
            2,
            smithay::utils::Rectangle::new((1, 0).into(), (2, 2).into()),
        );
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            out.chunks(4).map(|p| p[0]).collect::<Vec<_>>(),
            vec![1, 2, 4, 5]
        );
    }
}
