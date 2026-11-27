//! Close animation. When Wayhoe asks a window to close it first renders the
//! window into a texture; if the client then really destroys it, that picture
//! shrinks and fades where the window was. An app that closes itself gets the
//! same effect from its last frame still held by the renderer (title bar
//! excluded), when the client hasn't already dropped its buffer.
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::{texture::TextureRenderElement, utils::{Relocate, RelocateRenderElement, RescaleRenderElement}, Id, Kind},
            gles::{GlesRenderer, GlesTexture},
            Bind, Offscreen, Renderer,
        },
    },
    desktop::Window,
    utils::{Buffer, IsAlive, Logical, Point, Rectangle, Size, Transform},
};
use std::time::Instant;

use crate::{
    render::{InnerElement, WayhoeElement},
    Wayhoe,
};

const DURATION: f32 = 0.2;

pub struct Snapshot {
    pub window: Window,
    pub tex: GlesTexture,
    /// global frame (title bar included)
    pub frame: Rectangle<i32, Logical>,
    pub taken: Instant,
}

pub struct Ghost {
    tex: GlesTexture,
    frame: Rectangle<i32, Logical>,
    start: Instant,
}

impl Wayhoe {
    /// Asks the client to close `w`; the snapshot is taken on the next frame.
    pub fn close(&mut self, w: &Window) {
        self.close_requests.borrow_mut().push(w.clone());
        self.wake();
    }

    /// Renders pending close requests into snapshots, then sends the close.
    pub fn take_close_snapshots(&mut self, r: &mut GlesRenderer) {
        let reqs: Vec<Window> = std::mem::take(&mut *self.close_requests.borrow_mut());
        // stale pictures of windows that never went away (e.g. "save changes?")
        self.snapshots.retain(|s| s.taken.elapsed().as_secs() < 5 && s.window.alive());
        for w in reqs {
            if let (Some(frame), Some(loc)) = (self.frame_of(&w), self.space.element_location(&w)) {
                if !win_animating(&w) {
                    match self.snapshot(r, &w, loc, frame) {
                        Ok(tex) => {
                            self.snapshots.retain(|s| s.window != w);
                            self.snapshots.push(Snapshot { window: w.clone(), tex, frame, taken: Instant::now() });
                        }
                        Err(e) => tracing::debug!("close snapshot: {e}"),
                    }
                }
            }
            if let Some(t) = w.toplevel() {
                t.send_close();
            } else if let Some(x) = w.x11_surface() {
                let _ = x.close();
            }
        }
    }

    fn snapshot(&mut self, r: &mut GlesRenderer, w: &Window, loc: Point<i32, Logical>, frame: Rectangle<i32, Logical>) -> Result<GlesTexture, Box<dyn std::error::Error>> {
        let scale = crate::render::render_scale();
        let size = frame.size.to_f64().to_physical(scale).to_i32_round();
        let mut elements = vec![];
        // elements relative to the frame's top-left corner
        self.window_elements(r, w, loc, frame.loc, true, None, &mut elements);
        let mut tex: GlesTexture = r.create_buffer(Fourcc::Abgr8888, Size::<i32, Buffer>::from((size.w, size.h)))?;
        {
            let mut fb = r.bind(&mut tex)?;
            let mut damage = OutputDamageTracker::new(size, scale, Transform::Normal);
            damage.render_output(r, &mut fb, 0, &elements, [0.0, 0.0, 0.0, 0.0])?;
        }
        Ok(tex)
    }

    /// The client destroyed `w`: start its ghost if we have a picture.
    pub fn start_ghost(&mut self, w: &Window) {
        if let Some(i) = self.snapshots.iter().position(|s| &s.window == w) {
            let s = self.snapshots.remove(i);
            self.ghosts.push(Ghost { tex: s.tex, frame: s.frame, start: Instant::now() });
            self.wake();
            return;
        }
        // closed by the app itself: the last frame we drew of it
        let Some(loc) = self.space.element_location(w) else { return };
        let last = crate::state::win_data(w).last_frame.take();
        if let Some((tex, rel)) = last {
            self.ghosts.push(Ghost { tex, frame: Rectangle::new(loc + rel.loc, rel.size), start: Instant::now() });
            self.wake();
        }
    }

    pub fn ghosts_animating(&self) -> bool {
        !self.ghosts.is_empty()
    }

    pub fn ghost_elements(&mut self, r: &GlesRenderer, output_loc: Point<i32, Logical>, out: &mut Vec<WayhoeElement>) {
        self.ghosts.retain(|g| g.start.elapsed().as_secs_f32() < DURATION);
        let scale = crate::render::render_scale();
        for g in &self.ghosts {
            let t = crate::shell::ease_out(g.start.elapsed().as_secs_f32() / DURATION);
            let rect = Rectangle::new(g.frame.loc - output_loc, g.frame.size);
            let el = TextureRenderElement::from_static_texture(
                Id::new(),
                r.context_id(),
                rect.loc.to_f64().to_physical(scale),
                g.tex.clone(),
                scale.ceil() as i32,
                Transform::Normal,
                Some(1.0 - t),
                None,
                Some(rect.size),
                None,
                Kind::Unspecified,
            );
            let center = (rect.loc.to_f64() + rect.size.to_f64().downscale(2.0)).to_physical(scale).to_i32_round();
            let scaled = RescaleRenderElement::from_element(InnerElement::Texture(el), center, 1.0 - 0.08 * t as f64);
            out.push(RelocateRenderElement::from_element(scaled, (0, 0), Relocate::Relative).into());
        }
    }
}

fn win_animating(w: &Window) -> bool {
    crate::state::win_data(w).anim.is_some()
}
