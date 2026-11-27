//! wlr-screencopy-unstable-v1: lets xdg-desktop-portal-wlr (screen sharing in
//! browsers, Discord, OBS) and tools like grim read the screen. shm buffers only.
//! `copy` is answered on the next frame; `copy_with_damage` waits until the
//! output actually changes.
use smithay::{
    backend::renderer::{element::Element, gles::GlesRenderer},
    output::Output,
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
            zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
        },
        wayland_server::{
            protocol::{wl_buffer::WlBuffer, wl_shm},
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        },
    },
    utils::{Physical, Rectangle},
};

use crate::{render::WayhoeElement, Wayhoe};

pub struct FrameInfo {
    output: Option<Output>,
    region: Rectangle<i32, Physical>,
    cursor: bool,
}

pub struct Pending {
    frame: ZwlrScreencopyFrameV1,
    buffer: WlBuffer,
    with_damage: bool,
}

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<Wayhoe, ZwlrScreencopyManagerV1, _>(3, ());
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for Wayhoe {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, resource: New<ZwlrScreencopyManagerV1>, _: &(), data_init: &mut DataInit<'_, Self>) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for Wayhoe {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_screencopy_manager_v1::Request;
        let (frame, cursor, wl_output, region) = match request {
            Request::CaptureOutput { frame, overlay_cursor, output } => (frame, overlay_cursor != 0, output, None),
            Request::CaptureOutputRegion { frame, overlay_cursor, output, x, y, width, height } => {
                (frame, overlay_cursor != 0, output, Some((x, y, width, height)))
            }
            _ => return,
        };
        let output = Output::from_resource(&wl_output);
        let size = output.as_ref().and_then(|o| o.current_mode()).map(|m| m.size).unwrap_or_default();
        let scale = output.as_ref().map(|o| o.current_scale().fractional_scale()).unwrap_or(1.0);
        let full = Rectangle::from_size(size);
        let region = match region {
            // logical region -> physical pixels, clipped to the output
            Some((x, y, w, h)) => {
                let r = Rectangle::<i32, Physical>::new(((x as f64 * scale) as i32, (y as f64 * scale) as i32).into(), ((w as f64 * scale) as i32, (h as f64 * scale) as i32).into());
                r.intersection(full).unwrap_or_default()
            }
            None => full,
        };
        let usable = output.is_some() && region.size.w > 0 && region.size.h > 0 && !state.locked();
        let frame = data_init.init(frame, FrameInfo { output, region, cursor });
        if !usable {
            frame.failed();
            return;
        }
        let (w, h) = (region.size.w as u32, region.size.h as u32);
        frame.buffer(wl_shm::Format::Argb8888, w, h, w * 4);
        if frame.version() >= 3 {
            frame.buffer_done();
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, FrameInfo> for Wayhoe {
    fn request(
        state: &mut Self,
        _: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        _: &FrameInfo,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use zwlr_screencopy_frame_v1::Request;
        let (buffer, with_damage) = match request {
            Request::Copy { buffer } => (buffer, false),
            Request::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        state.screencopy.push(Pending { frame: frame.clone(), buffer, with_damage });
        if !with_damage {
            state.wake();
        }
    }
}

impl Wayhoe {
    /// After `elements` were built for `output` (`damaged`: the frame changed).
    pub fn fulfil_screencopy(&mut self, r: &mut GlesRenderer, elements: &[WayhoeElement], output: &Output, damaged: bool) {
        self.record_frame(r, elements, output);
        if self.screencopy.is_empty() {
            return;
        }
        let mine = |p: &Pending| p.frame.data::<FrameInfo>().and_then(|i| i.output.as_ref()) == Some(output);
        let (ready, rest): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut self.screencopy).into_iter().partition(|p| mine(p) && (damaged || !p.with_damage));
        self.screencopy = rest.into_iter().filter(|p| p.frame.is_alive()).collect();
        if ready.is_empty() {
            return;
        }
        let size = output.current_mode().map(|m| m.size).unwrap_or_default();
        let mut cache: [Option<Vec<u8>>; 2] = [None, None];
        let t = std::time::Duration::from(self.clock.now());
        for p in ready {
            let Some(info) = p.frame.data::<FrameInfo>() else { continue };
            if self.locked() {
                p.frame.failed();
                continue;
            }
            let slot = info.cursor as usize;
            if cache[slot].is_none() {
                let visible: Vec<&WayhoeElement> = elements.iter().filter(|e| info.cursor || e.kind() != smithay::backend::renderer::element::Kind::Cursor).collect();
                cache[slot] = crate::screenshot::render_refs(r, &visible, size).ok();
            }
            let Some(rgba) = cache[slot].as_ref() else {
                p.frame.failed();
                continue;
            };
            let reg = info.region;
            let ok = smithay::wayland::shm::with_buffer_contents_mut(&p.buffer, |ptr, len, data| {
                if data.width != reg.size.w || data.height != reg.size.h || data.format != wl_shm::Format::Argb8888 && data.format != wl_shm::Format::Xrgb8888 {
                    return false;
                }
                // SAFETY: smithay hands us the client's mapped pool for the duration of the call
                let dst = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
                for y in 0..reg.size.h {
                    let src_row = (((reg.loc.y + y) * size.w + reg.loc.x) * 4) as usize;
                    let dst_row = data.offset as usize + (y * data.stride) as usize;
                    for x in 0..reg.size.w as usize {
                        let (s, d) = (src_row + x * 4, dst_row + x * 4);
                        if d + 3 >= len || s + 3 >= rgba.len() {
                            return false;
                        }
                        // RGBA -> BGRA (wl_shm ARGB8888 is little-endian)
                        dst[d] = rgba[s + 2];
                        dst[d + 1] = rgba[s + 1];
                        dst[d + 2] = rgba[s];
                        dst[d + 3] = 255;
                    }
                }
                true
            });
            if !matches!(ok, Ok(true)) {
                p.frame.failed();
                continue;
            }
            p.frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
            if p.with_damage {
                p.frame.damage(0, 0, reg.size.w as u32, reg.size.h as u32);
            }
            let secs = t.as_secs();
            p.frame.ready((secs >> 32) as u32, secs as u32, t.subsec_nanos());
        }
    }
}
