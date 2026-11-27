//! Builds the element list for one output, front to back.
use crate::{
    render::{ClippedSurface, WayhoeElement},
    shell::{deco, hash_of},
    state::{deco_h, is_ssd, title, win_data},
    Wayhoe,
};
use smithay::{
    backend::renderer::{
        element::{
            memory::MemoryRenderBufferRenderElement,
            surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
            AsRenderElements, Kind,
        },
        gles::GlesRenderer,
    },
    desktop::{layer_map_for_output, PopupManager, Window},
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    output::Output,
    utils::{Logical, Physical, Point, Rectangle, Scale},
    wayland::{compositor::with_states, shell::wlr_layer::Layer},
};
use std::time::Duration;

fn layer_elements(
    r: &mut GlesRenderer,
    output: &Output,
    layer: Layer,
    out: &mut Vec<WayhoeElement>,
) {
    let map = layer_map_for_output(output);
    for l in map.layers_on(layer).rev() {
        if let Some(geo) = map.layer_geometry(l) {
            out.extend(
                AsRenderElements::<GlesRenderer>::render_elements::<
                    WaylandSurfaceRenderElement<GlesRenderer>,
>(l, r, geo.loc.to_f64().to_physical(crate::render::render_scale()).to_i32_round(), Scale::from(crate::render::render_scale()), 1.0)
                .into_iter()
                .map(WayhoeElement::from),
            );
        }
    }
}

impl Wayhoe {
    fn cursor_elements(
        &mut self,
        r: &mut GlesRenderer,
        output_loc: Point<i32, Logical>,
        out: &mut Vec<WayhoeElement>,
    ) {
        let pos = self.seat.get_pointer().unwrap().current_location() - output_loc.to_f64();
        if let CursorImageStatus::Surface(s) = &self.cursor_status {
            if !smithay::utils::IsAlive::alive(s) {
                self.cursor_status = CursorImageStatus::default_named();
            }
        }
        match self.cursor_status.clone() {
            CursorImageStatus::Hidden => {}
            CursorImageStatus::Surface(surface) => {
                let hotspot = with_states(&surface, |s| {
                    s.data_map
                        .get::<CursorImageSurfaceData>()
                        .map(|d| d.lock().unwrap().hotspot)
                        .unwrap_or_default()
                });
                let scale = crate::render::render_scale();
                let loc: Point<i32, Physical> = (pos - hotspot.to_f64()).to_physical(scale).to_i32_round();
                out.extend(render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(r, &surface, loc, scale, 1.0, Kind::Cursor).into_iter().map(WayhoeElement::from));
            }
            CursorImageStatus::Named(icon) => {
                let t = self.start_time.elapsed().as_millis() as u32;
                let scale = crate::render::render_scale();
                // shake-to-find: briefly a much bigger pointer
                let grow = match self.big_cursor_until {
                    Some(u) if std::time::Instant::now() < u => 3,
                    _ => 1,
                };
                let si = scale.ceil() as u32;
                let px = self.config.cursor_size * si * grow;
                if let Some((buf, hot)) = self.cursor.get_sized(icon.name(), t, px, si) {
                    let loc = (pos - hot.to_f64()).to_physical(scale);
                    if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                        r,
                        loc,
                        &buf,
                        None,
                        None,
                        None,
                        Kind::Cursor,
                    ) {
                        out.push(e.into());
                    }
                }
            }
        }
    }

    /// `loc`: where the window's geometry sits (global), animations included.
    pub(crate) fn window_elements(
        &mut self,
        r: &mut GlesRenderer,
        w: &Window,
        loc: Point<i32, Logical>,
        output_loc: Point<i32, Logical>,
        focused: bool,
        stage: Option<(f64, f64, Point<i32, Logical>)>,
        out: &mut Vec<WayhoeElement>,
    ) {
        use crate::render::InnerElement;
        let Some(surface) = crate::state::surface_of(w) else { return };
        let Some(shaders) = self.ui.shaders.as_ref() else {
            return;
        };
        let geo = w.geometry();
        let loc = loc - output_loc;
        let render_loc = loc - geo.loc;
        let dh = deco_h(w);
        let ssd = is_ssd(w);
        let theme = self.ui.theme;
        let radius = self.config.corner_radius;
        let scale = crate::render::render_scale();
        let mut d = win_data(w);
        let fullscreen = d.fullscreen;
        // open / minimize / restore: scale around the window center, slide to the Dock
        let (mut anim_scale, mut toward, alpha) = d.anim.map(|a| a.sample()).unwrap_or((1.0, 0.0, 1.0));
        let mut target = d.anim.map(|a| a.target - output_loc).unwrap_or_default();
        // Stage Manager thumbnail: shrink toward the strip slot
        if let Some((k, scale, center)) = stage {
            anim_scale *= scale;
            toward = toward.max(k);
            target = center - output_loc;
        }
        let frame = Rectangle::new((loc.x, loc.y - dh).into(), (geo.size.w, geo.size.h + dh).into());

        // popups float above everything of this window and are never clipped or scaled
        for (popup, offset) in PopupManager::popups_for_surface(&surface) {
            let ploc = render_loc + offset - popup.geometry().loc;
            out.extend(
                render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(r, popup.wl_surface(), ploc.to_f64().to_physical(scale).to_i32_round(), scale, alpha, Kind::Unspecified)
                    .into_iter()
                    .map(WayhoeElement::from),
            );
        }
        if let Some(ctx) = self.gl_context.clone() {
            let geo_loc = geo.loc;
            d.last_frame = smithay::backend::renderer::utils::with_renderer_surface_state(&surface, |s| {
                let v = s.view()?;
                Some((s.texture::<smithay::backend::renderer::gles::GlesTexture>(ctx)?.clone(), Rectangle::new(v.offset - geo_loc, v.dst)))
            })
            .flatten()
            .or(d.last_frame.take());
        }
        let mut parts: Vec<InnerElement> = vec![];
        if ssd && !fullscreen {
            let t = title(w);
            let hover = d.hover_buttons;
            let res = &self.ui.res;
            let rect = Rectangle::new(frame.loc, (frame.size.w, dh).into());
            d.deco.update(hash_of((&t, focused, hover, theme.dark, rect.size.w, radius as i32)), rect, |p| {
                deco::draw_titlebar(p, res, theme, &t, focused, hover, radius);
            });
            if let Some(e) = d.deco.memory_element(r, alpha) {
                parts.push(e.into());
            }
        }
        if !fullscreen {
            let key = hash_of((frame.loc.x, frame.loc.y, frame.size.w, frame.size.h, theme.dark));
            if d.border.as_ref().map(|b| b.0) != Some(key) {
                let c = if theme.dark { [1.0, 1.0, 1.0, 0.14] } else { [0.0, 0.0, 0.0, 0.12] };
                d.border = Some((key, shaders.rrect(frame, radius, 1.0, [0.0; 4], c)));
            }
            if alpha >= 1.0 {
                parts.push(d.border.as_ref().unwrap().1.clone().into());
            }
        }
        let clip = Rectangle::new(loc.to_f64().to_physical(scale).to_i32_round(), geo.size.to_f64().to_physical(scale).to_i32_round());
        let radii = if fullscreen {
            [0.0; 4]
        } else if ssd {
            [0.0, 0.0, radius, radius]
        } else {
            [radius; 4]
        };
        for e in render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(r, &surface, render_loc.to_f64().to_physical(scale).to_i32_round(), scale, alpha, Kind::Unspecified) {
            if fullscreen {
                parts.push(e.into());
            } else {
                parts.push(ClippedSurface::new(e, shaders.clip.clone(), clip, radii, scale).into());
            }
        }
        if !fullscreen {
            let key = hash_of((frame.loc.x, frame.loc.y, frame.size.w, frame.size.h, focused, theme.dark, (alpha * 20.0) as i32));
            if d.shadow.as_ref().map(|s| s.0) != Some(key) {
                let (blur, dy, a) = if focused { (34.0, 14.0, if theme.dark { 0.6 } else { 0.38 }) } else { (20.0, 7.0, if theme.dark { 0.45 } else { 0.22 }) };
                d.shadow = Some((key, shaders.shadow(frame, radius, blur, dy, [0.0, 0.0, 0.0, a * alpha])));
            }
            parts.push(d.shadow.as_ref().unwrap().1.clone().into());
        }
        drop(d);
        if anim_scale == 1.0 && toward == 0.0 {
            out.extend(parts.into_iter().map(crate::render::outer));
            return;
        }
        let center = Point::<f64, Logical>::from((frame.loc.x as f64 + frame.size.w as f64 / 2.0, frame.loc.y as f64 + frame.size.h as f64 / 2.0));
        let goal = center + (target.to_f64() - center).upscale(toward);
        let origin = center.to_physical(scale).to_i32_round();
        let shift = (goal - center).to_physical(scale).to_i32_round();
        for e in parts {
            out.push(
                smithay::backend::renderer::element::utils::RelocateRenderElement::from_element(
                    smithay::backend::renderer::element::utils::RescaleRenderElement::from_element(e, origin, anim_scale),
                    shift,
                    smithay::backend::renderer::element::utils::Relocate::Relative,
                )
                .into(),
            );
        }
    }

    /// Everything to draw on `output`, front-most first.
    /// Like `scene_inner`, but a bug while building one frame skips that frame
    /// instead of taking the whole session (and every app) down.
    pub fn scene(&mut self, r: &mut GlesRenderer, output: &Output) -> Vec<WayhoeElement> {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.scene_inner(r, output))) {
            Ok(v) => v,
            Err(_) => {
                tracing::error!("frame skipped after a panic (see crash.log)");
                vec![]
            }
        }
    }

    fn scene_inner(&mut self, r: &mut GlesRenderer, output: &Output) -> Vec<WayhoeElement> {
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            tracing::info!("first frame after {} ms", self.start_time.elapsed().as_millis());
        }
        self.frame_stats.begin();
        self.dirty.remove(&output.name());
        crate::render::set_render_scale(output.current_scale().fractional_scale());
        self.finish_window_anims();
        self.take_close_snapshots(r);
        if self.gl_context.is_none() {
            self.gl_context = Some(smithay::backend::renderer::Renderer::context_id(r));
        }
        self.ui.app_menu = self.focused_app_menu();
        self.ui.stage_manager = self.stage_manager;
        self.ui.recording = self.recorder.as_ref().map(|r| r.started);
        self.ui.perf = self.frame_stats.hud.then(|| self.frame_stats.hud_text());
        self.ui.app_menu_layouts = self.appmenus.layouts.clone();
        if std::mem::take(&mut self.debug_panic) {
            panic!("debug-panic requested over IPC");
        }
        let Some(geo) = self.space.output_geometry(output) else {
            return vec![];
        };
        let primary = self.output().as_ref() == Some(output);
        let size = (geo.size.w, geo.size.h);
        self.ui.fullscreen = self.has_fullscreen();
        let Some((wall, wall_blur, wall_blur_size, dark_text)) =
            self.ui.background(r, &output.name(), size, &self.config)
        else {
            return vec![];
        };
        self.mission_tick();
        if self.mission.is_some() && primary && !self.locked() && !self.ui.blanked {
            let mut out = vec![];
            self.cursor_elements(r, geo.loc, &mut out);
            self.mission_elements(r, geo.loc, &mut out);
            out.push(wall);
            return out;
        }

        // desktop switch: slide the old desktop out and the new one in
        let (shift_new, leaving) = match &self.ws_anim {
            Some((start, old, dir)) if start.elapsed().as_secs_f32() < crate::shell::SPRING_SECS => {
                let e = crate::shell::spring(start.elapsed().as_secs_f32());
                let w = geo.size.w as f32;
                (
                    (*dir as f32 * w * (1.0 - e)) as i32,
                    Some((old.clone(), (-*dir as f32 * w * e) as i32)),
                )
            }
            _ => {
                self.ws_anim = None;
                (0, None)
            }
        };

        // everything the shell floats over
        let mut below = vec![];
        if !self.ui.fullscreen {
            layer_elements(r, output, Layer::Top, &mut below);
        }
        self.ghost_elements(r, geo.loc, &mut below);
        // X11 menus and tooltips (override-redirect) above all windows
        for x in self.x11_or.iter().rev() {
            if let Some(s) = x.wl_surface() {
                let scale = crate::render::render_scale();
                let loc = (x.geometry().loc - geo.loc).to_f64().to_physical(scale).to_i32_round();
                below.extend(
                    render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(r, &s, loc, scale, 1.0, Kind::Unspecified)
                        .into_iter()
                        .map(WayhoeElement::from),
                );
            }
        }
        let focused = self.focused_window();
        let windows: Vec<Window> = self.space.elements().rev().cloned().collect();
        let slots = if self.stage_manager || self.stage_animating() { self.stage_slots() } else { vec![] };
        for w in &windows {
            let on_output = self.frame_of(w).map(|f| f.overlaps(geo)).unwrap_or(false);
            let stage = if slots.is_empty() && !self.stage_animating() { None } else { self.stage_transform(w, &slots) };
            // only each app's top window stands for it in the strip
            if let Some((k, _, _)) = stage {
                if k > 0.99 && !slots.iter().any(|(_, top, _)| top == w) {
                    continue;
                }
            }
            if let (true, Some(loc)) = (on_output || shift_new != 0 || stage.is_some(), self.space.element_location(w))
            {
                self.window_elements(
                    r,
                    w,
                    loc + Point::from((shift_new, 0)),
                    geo.loc,
                    Some(w) == focused.as_ref(),
                    stage,
                    &mut below,
                );
            }
        }
        if let Some((old, shift)) = leaving {
            for (w, loc) in old.iter().rev() {
                self.window_elements(
                    r,
                    w,
                    *loc + Point::from((shift, 0)),
                    geo.loc,
                    false,
                    None,
                    &mut below,
                );
            }
        }
        layer_elements(r, output, Layer::Bottom, &mut below);
        if primary && !self.ui.fullscreen {
            below.extend(self.ui.render_widgets(r, &self.config, &wall_blur, wall_blur_size));
        }
        layer_elements(r, output, Layer::Background, &mut below);
        below.push(wall);

        let mut out = vec![];
        if self.ui.blanked {
            if let Some(s) = self.ui.shaders.as_ref() {
                out.push(
                    s.rrect(
                        Rectangle::from_size(geo.size),
                        0.0,
                        0.0,
                        [0.0, 0.0, 0.0, 1.0],
                        [0.0; 4],
                    )
                    .into(),
                );
            }
            return out;
        }
        self.cursor_elements(r, geo.loc, &mut out);
        if self.locked() {
            // privacy: only the wallpaper and the lock UI
            if primary {
                out.extend(
                    self.ui
                        .render_lock(r, size, &self.config, wall_blur, wall_blur_size),
                );
            }
            out.push(below.pop().unwrap());
            return out;
        }
        layer_elements(r, output, Layer::Overlay, &mut out);
        if primary {
            self.ui.input_label = self.layout_label();
            let wins = self.win_infos();
            let (blur, blur_size) = if self.ui.needs_backdrop() {
                self.ui
                    .backdrop(r, size, &below)
                    .unwrap_or((wall_blur, wall_blur_size))
            } else {
                (wall_blur, wall_blur_size)
            };
            out.extend(
                self.ui
                    .render(r, size, &wins, &self.config, blur, blur_size, dark_text),
            );
        }
        out.extend(below);
        // boot: fade in from black
        let t = self.start_time.elapsed().as_secs_f32();
        if t < 0.9 {
            if let Some(s) = self.ui.shaders.as_ref() {
                let a = 1.0 - crate::shell::ease_out(t / 0.9);
                out.insert(0, s.rrect(Rectangle::from_size(geo.size), 0.0, 0.0, [0.0, 0.0, 0.0, a], [0.0; 4]).into());
            }
        }
        out
    }

    /// Frame callbacks and bookkeeping after `output` was presented.
    pub fn post_render(&mut self, output: &Output) {
        self.sync_x11_positions();
        let hz = output.current_mode().map(|m| m.refresh as f32 / 1000.0).filter(|h| *h > 1.0).unwrap_or(60.0);
        let animating = self.needs_render(output);
        self.frame_stats.end(1000.0 / hz, animating);
        let time = self.start_time.elapsed();
        let throttle = Some(Duration::from_millis(995 / 60));
        for w in self.space.elements() {
            w.send_frame(output, time, throttle, |_, _| Some(output.clone()));
        }
        // minimized and not-yet-mapped windows still need frames to make progress
        for w in self.minimized.iter().chain(self.pending.iter()) {
            w.send_frame(output, time, throttle, |_, _| Some(output.clone()));
        }
        {
            let map = layer_map_for_output(output);
            for l in map.layers() {
                l.send_frame(output, time, throttle, |_, _| Some(output.clone()));
            }
        }
        if let CursorImageStatus::Surface(s) = &self.cursor_status {
            smithay::desktop::utils::send_frames_surface_tree(s, output, time, throttle, |_, _| {
                Some(output.clone())
            });
        }
        self.space.refresh();
        self.popups.cleanup();
        layer_map_for_output(output).cleanup();
        let _ = self.display_handle.flush_clients();
    }
}
