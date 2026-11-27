//! XCursor theme loading (named cursors) as memory buffers.
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    utils::{Logical, Point, Transform},
};
use std::collections::HashMap;

struct Frame {
    buf: MemoryRenderBuffer,
    hotspot: Point<i32, Logical>,
    delay: u32,
}

pub struct Cursor {
    theme: xcursor::CursorTheme,
    size: u32,
    cache: HashMap<String, Option<Vec<Frame>>>,
}

fn fallback_names(name: &str) -> &'static [&'static str] {
    match name {
        "default" => &["default", "left_ptr", "arrow"],
        "pointer" => &["pointer", "hand2", "pointing_hand"],
        "text" => &["text", "xterm", "ibeam"],
        "grabbing" => &["grabbing", "closedhand", "fleur"],
        "move" => &["move", "fleur", "grabbing"],
        "wait" | "progress" => &["wait", "watch", "progress", "left_ptr_watch"],
        "n-resize" | "s-resize" | "ns-resize" => {
            &["ns-resize", "n-resize", "size_ver", "sb_v_double_arrow"]
        }
        "e-resize" | "w-resize" | "ew-resize" => {
            &["ew-resize", "e-resize", "size_hor", "sb_h_double_arrow"]
        }
        "nw-resize" | "se-resize" | "nwse-resize" => &[
            "nwse-resize",
            "nw-resize",
            "size_fdiag",
            "bottom_right_corner",
        ],
        "ne-resize" | "sw-resize" | "nesw-resize" => &[
            "nesw-resize",
            "ne-resize",
            "size_bdiag",
            "bottom_left_corner",
        ],
        _ => &["default", "left_ptr"],
    }
}

impl Cursor {
    pub fn new(theme: &str, size: u32) -> Self {
        let theme = std::env::var("XCURSOR_THEME")
            .ok()
            .filter(|_| theme.is_empty())
            .unwrap_or_else(|| theme.to_string());
        // children (and xwayland-satellite) should match
        std::env::set_var("XCURSOR_THEME", &theme);
        std::env::set_var("XCURSOR_SIZE", size.to_string());
        Cursor {
            theme: xcursor::CursorTheme::load(&theme),
            size,
            cache: HashMap::new(),
        }
    }

    fn load(&self, name: &str, px: u32, scale: u32) -> Option<Vec<Frame>> {
        let names = std::iter::once(name).chain(fallback_names(name).iter().copied());
        for n in names {
            let Some(path) = self.theme.load_icon(n) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Some(images) = xcursor::parser::parse_xcursor(&bytes) else {
                continue;
            };
            // the size closest to the requested one
            let best = images
                .iter()
                .map(|i| i.size)
                .min_by_key(|s| (*s as i32 - px as i32).abs())?;
            let frames: Vec<Frame> = images
                .iter()
                .filter(|i| i.size == best)
                .map(|i| Frame {
                    // RGBA bytes in memory = DRM Abgr8888 on little endian
                    buf: MemoryRenderBuffer::from_slice(
                        &i.pixels_rgba,
                        Fourcc::Abgr8888,
                        (i.width as i32, i.height as i32),
                        scale as i32,
                        Transform::Normal,
                        None,
                    ),
                    hotspot: ((i.xhot / scale) as i32, (i.yhot / scale) as i32).into(),
                    delay: i.delay.max(1),
                })
                .collect();
            if !frames.is_empty() {
                return Some(frames);
            }
        }
        None
    }

    /// Buffer and hotspot of a named cursor at `time_ms` (for animated cursors).
    pub fn get(&mut self, name: &str, time_ms: u32, scale: u32) -> Option<(MemoryRenderBuffer, Point<i32, Logical>)> {
        let scale = scale.max(1);
        self.get_sized(name, time_ms, self.size * scale, scale)
    }

    /// `px`: wanted image size in device pixels; `scale`: buffer scale.
    pub fn get_sized(&mut self, name: &str, time_ms: u32, px: u32, scale: u32) -> Option<(MemoryRenderBuffer, Point<i32, Logical>)> {
        let key = format!("{name}@{px}x{scale}");
        if !self.cache.contains_key(&key) {
            let frames = self.load(name, px, scale);
            if frames.is_none() {
                tracing::warn!("cursor {name} not found in theme");
            }
            self.cache.insert(key.clone(), frames);
        }
        let frames = self.cache.get(&key)?.as_ref()?;
        let total: u32 = frames.iter().map(|f| f.delay).sum();
        let mut t = time_ms % total.max(1);
        for f in frames {
            if t < f.delay {
                return Some((f.buf.clone(), f.hotspot));
            }
            t -= f.delay;
        }
        frames.first().map(|f| (f.buf.clone(), f.hotspot))
    }
}
