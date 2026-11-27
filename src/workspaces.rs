//! Spaces (virtual desktops) and Mission Control.
//!
//! Only the current desktop's windows live in `space`; the others are parked
//! in `ws_stash` with their positions. Mission Control spreads the current
//! desktop's windows into a grid and shows a strip of desktops on top.
use std::time::Instant;

use smithay::{
    backend::renderer::{
        element::{
            surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
            utils::{Relocate, RelocateRenderElement, RescaleRenderElement},
            Kind,
        },
        gles::GlesRenderer,
    },
    desktop::Window,
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
};

use crate::{
    render::{InnerElement, WayhoeElement},
    shell::{
        contains,
        draw::{blit, fill_rrect, stroke_rrect, Rgba, Weight},
        ease_out, hash_of, Layer, MENUBAR_H,
    },
    state::{deco_h, title, win_data},
    Wayhoe,
};

pub const MAX_DESKTOPS: usize = 9;
const BAR_H: i32 = 150;

pub struct MissionItem {
    pub win: Window,
    pub from: Rectangle<i32, Logical>,
    pub to: Rectangle<i32, Logical>,
}

pub struct Mission {
    pub opened: Instant,
    pub closing: Option<Instant>,
    pub items: Vec<MissionItem>,
    pub hover: Option<usize>,
    pub tiles: Vec<Rectangle<i32, Logical>>,
    pub plus: Rectangle<i32, Logical>,
    pub pick: Option<Window>,
    bar: Layer,
    labels: Layer,
}

impl Mission {
    /// 0 = windows in place, 1 = spread out.
    pub fn progress(&self) -> f32 {
        match self.closing {
            Some(t) => 1.0 - ease_out(t.elapsed().as_secs_f32() / 0.25),
            None => ease_out(self.opened.elapsed().as_secs_f32() / 0.3),
        }
    }

    pub fn done_closing(&self) -> bool {
        self.closing
            .map(|t| t.elapsed().as_secs_f32() >= 0.25)
            .unwrap_or(false)
    }

    pub fn animating(&self) -> bool {
        self.closing.is_some() || self.opened.elapsed().as_secs_f32() < 0.35
    }
}

fn lerp(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>, t: f32) -> Rectangle<i32, Logical> {
    let l = |x: i32, y: i32| (x as f32 + (y - x) as f32 * t).round() as i32;
    Rectangle::new(
        (l(a.loc.x, b.loc.x), l(a.loc.y, b.loc.y)).into(),
        (l(a.size.w, b.size.w).max(1), l(a.size.h, b.size.h).max(1)).into(),
    )
}

/// Grid layout keeping each window's aspect ratio.
pub fn grid(
    frames: &[Rectangle<i32, Logical>],
    area: Rectangle<i32, Logical>,
) -> Vec<Rectangle<i32, Logical>> {
    let n = frames.len();
    if n == 0 {
        return vec![];
    }
    let cols = ((n as f32 * area.size.w as f32 / area.size.h as f32 / 1.6)
        .sqrt()
        .ceil() as usize)
        .clamp(1, n);
    let rows = n.div_ceil(cols);
    let (cw, ch) = (area.size.w / cols as i32, area.size.h / rows as i32);
    frames
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let (c, r) = (i % cols, i / cols);
            // center the last, shorter row
            let in_row = if r == rows - 1 { n - r * cols } else { cols };
            let x0 = area.loc.x + (area.size.w - in_row as i32 * cw) / 2;
            let (bw, bh) = ((cw - 40).max(20) as f32, (ch - 50).max(20) as f32);
            let s = (bw / f.size.w as f32).min(bh / f.size.h as f32).min(1.0);
            let (w, h) = ((f.size.w as f32 * s) as i32, (f.size.h as f32 * s) as i32);
            Rectangle::new(
                (
                    x0 + c as i32 * cw + (cw - w) / 2,
                    area.loc.y + r as i32 * ch + (ch - h) / 2 - 10,
                )
                    .into(),
                (w, h).into(),
            )
        })
        .collect()
}

impl Wayhoe {
    pub fn ws_count(&self) -> usize {
        self.ws_stash.len()
    }

    /// Every window on every desktop, minimized included.
    pub fn all_windows(&self) -> Vec<Window> {
        self.space
            .elements()
            .cloned()
            .chain(self.minimized.iter().cloned())
            .chain(self.ws_stash.iter().flatten().map(|(w, _)| w.clone()))
            .collect()
    }

    pub fn workspace_of(&self, w: &Window) -> Option<usize> {
        if self.space.elements().any(|e| e == w) {
            return Some(self.ws_current);
        }
        self.ws_stash
            .iter()
            .position(|ws| ws.iter().any(|(e, _)| e == w))
    }

    pub fn forget_window(&mut self, w: &Window) {
        for ws in &mut self.ws_stash {
            ws.retain(|(e, _)| e != w);
        }
        if let Some((_, old, _)) = &mut self.ws_anim {
            old.retain(|(e, _)| e != w);
        }
        if let Some(m) = &mut self.mission {
            m.items.retain(|i| &i.win != w);
        }
    }

    pub fn switch_workspace(&mut self, n: usize) {
        if n >= MAX_DESKTOPS || n == self.ws_current {
            return;
        }
        while self.ws_stash.len() <= n {
            self.ws_stash.push(vec![]);
        }
        let leaving: Vec<(Window, Point<i32, Logical>)> = self
            .space
            .elements()
            .filter_map(|w| Some((w.clone(), self.space.element_location(w)?)))
            .collect();
        for (w, _) in &leaving {
            self.space.unmap_elem(w);
        }
        let dir = if n > self.ws_current { 1 } else { -1 };
        self.ws_stash[self.ws_current] = leaving.clone();
        self.ws_anim = Some((Instant::now(), leaving, dir));
        self.ws_current = n;
        for (w, loc) in std::mem::take(&mut self.ws_stash[n]) {
            self.space.map_element(w, loc, true);
        }
        self.focus_top();
        tracing::info!("desktop {}", n + 1);
    }

    pub fn move_focused_to_workspace(&mut self, n: usize) {
        if n >= MAX_DESKTOPS || n == self.ws_current {
            return;
        }
        let Some(w) = self.focused_window() else {
            return;
        };
        while self.ws_stash.len() <= n {
            self.ws_stash.push(vec![]);
        }
        let Some(loc) = self.space.element_location(&w) else {
            return;
        };
        self.space.unmap_elem(&w);
        self.ws_stash[n].push((w, loc));
        self.focus_top();
    }

    pub fn toggle_mission(&mut self) {
        match &mut self.mission {
            Some(m) if m.closing.is_none() => m.closing = Some(Instant::now()),
            Some(_) => {}
            None => self.open_mission(),
        }
    }

    pub fn app_expose(&mut self) {
        if self.mission.is_some() {
            self.toggle_mission();
            return;
        }
        self.mission_app = self.focused_window().map(|w| crate::state::app_id(&w));
        self.open_mission();
        self.mission_app = None;
    }

    fn open_mission(&mut self) {
        if self.locked() {
            return;
        }
        self.ui.menu = None;
        self.ui.cc = None;
        self.ui.spotlight = None;
        let geo = self.output_geo();
        // stacking order, bottom first; grid ordered by on-screen position
        let mut wins: Vec<(Window, Rectangle<i32, Logical>)> = self
            .space
            .elements()
            .filter(|w| self.mission_app.as_ref().map(|a| crate::state::app_id(w) == *a).unwrap_or(true))
            .filter_map(|w| Some((w.clone(), self.frame_of(w)?)))
            .collect();
        let mut order: Vec<usize> = (0..wins.len()).collect();
        order.sort_by_key(|&i| (wins[i].1.loc.y / 200, wins[i].1.loc.x));
        let area = Rectangle::new(
            (geo.loc.x + 40, geo.loc.y + BAR_H + 20).into(),
            (geo.size.w - 80, geo.size.h - BAR_H - 80).into(),
        );
        let sorted: Vec<Rectangle<i32, Logical>> = order.iter().map(|&i| wins[i].1).collect();
        let targets = grid(&sorted, area);
        let mut to = vec![Rectangle::default(); wins.len()];
        for (k, &i) in order.iter().enumerate() {
            to[i] = targets[k];
        }
        let items = wins
            .drain(..)
            .zip(to)
            .map(|((win, from), to)| MissionItem { win, from, to })
            .collect();
        self.mission = Some(Mission {
            opened: Instant::now(),
            closing: None,
            items,
            hover: None,
            tiles: vec![],
            plus: Rectangle::default(),
            pick: None,
            bar: Layer::default(),
            labels: Layer::default(),
        });
    }

    /// Finish a closing Mission Control (called every frame).
    pub fn mission_tick(&mut self) {
        if self
            .mission
            .as_ref()
            .map(|m| m.done_closing())
            .unwrap_or(false)
        {
            let m = self.mission.take().unwrap();
            crate::trim_heap();
            if let Some(w) = m.pick {
                self.focus_window(Some(w), SERIAL_COUNTER.next_serial());
            }
        }
    }

    pub fn mission_motion(&mut self, p: Point<f64, Logical>) {
        if let Some(m) = &mut self.mission {
            let t = m.progress();
            m.hover = m
                .items
                .iter()
                .rposition(|i| contains(lerp(i.from, i.to, t), p));
        }
    }

    pub fn mission_press(&mut self, p: Point<f64, Logical>) {
        let Some(m) = &mut self.mission else { return };
        if m.closing.is_some() {
            return;
        }
        if let Some(i) = m.tiles.iter().position(|t| contains(*t, p)) {
            self.mission = None;
            self.switch_workspace(i);
            return;
        }
        if contains(m.plus, p) {
            if self.ws_stash.len() < MAX_DESKTOPS {
                self.ws_stash.push(vec![]);
            }
            return;
        }
        let t = m.progress();
        m.pick = m
            .items
            .iter()
            .rposition(|i| contains(lerp(i.from, i.to, t), p))
            .map(|i| m.items[i].win.clone());
        if let Some(w) = &m.pick {
            // the picked window lands on top
            self.space.raise_element(w, false);
        }
        if let Some(m) = &mut self.mission {
            m.closing = Some(Instant::now());
        }
    }

    /// Mission Control scene: desktops bar, scaled windows, dimmed wallpaper.
    pub fn mission_elements(
        &mut self,
        r: &mut GlesRenderer,
        output_loc: Point<i32, Logical>,
        out: &mut Vec<WayhoeElement>,
    ) {
        let geo = self.output_geo();
        let theme = self.ui.theme;
        let ws_count = self.ws_count();
        let current = self.ws_current;
        let thumb = self.ui.wall_thumb.clone();
        // window outlines for each desktop's thumbnail
        let outlines: Vec<Vec<Rectangle<i32, Logical>>> = (0..ws_count)
            .map(|i| {
                if i == current {
                    self.space
                        .elements()
                        .filter_map(|w| self.frame_of(w))
                        .collect()
                } else {
                    self.ws_stash[i]
                        .iter()
                        .map(|(w, l)| Rectangle::new(*l, w.geometry().size))
                        .collect()
                }
            })
            .collect();
        let Some(shaders) = self.ui.shaders.as_ref() else {
            return;
        };
        let Some(m) = self.mission.as_mut() else {
            return;
        };
        let t = m.progress();
        let res = &self.ui.res;

        // desktops bar
        let (tw, th) = (192, 108);
        let n = ws_count as i32;
        let total = n * tw + (n - 1) * 24;
        let x0 = geo.loc.x + (geo.size.w - total) / 2;
        let bar_y = geo.loc.y + MENUBAR_H + 4 - ((1.0 - t) * 60.0) as i32;
        m.tiles = (0..n)
            .map(|i| Rectangle::new((x0 + i * (tw + 24), bar_y).into(), (tw, th).into()))
            .collect();
        m.plus = Rectangle::new(
            (geo.loc.x + geo.size.w - 70, bar_y + th / 2 - 22).into(),
            (44, 44).into(),
        );
        let bar_rect = Rectangle::new((geo.loc.x, bar_y).into(), (geo.size.w, th + 26).into());
        let tiles = m.tiles.clone();
        let plus = m.plus;
        m.bar.update(
            hash_of((
                ws_count,
                current,
                &outlines
                    .iter()
                    .map(|o| {
                        o.iter()
                            .map(|r| (r.loc.x, r.loc.y, r.size.w))
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>(),
                theme.dark,
                geo.size.w,
            )),
            Rectangle::new(bar_rect.loc - output_loc, bar_rect.size),
            |p| {
                let sx = tw as f32 / geo.size.w as f32;
                for (i, tile) in tiles.iter().enumerate() {
                    let x = (tile.loc.x - bar_rect.loc.x) as f32;
                    match &thumb {
                        Some(img) => blit(p, img, x, 0.0, tw as f32, th as f32, 1.0),
                        None => fill_rrect(
                            p,
                            x,
                            0.0,
                            tw as f32,
                            th as f32,
                            8.0,
                            Rgba::hex(0x3a6fd8, 1.0),
                        ),
                    }
                    for o in &outlines[i] {
                        let (ox, oy) = (
                            x + (o.loc.x - geo.loc.x) as f32 * sx,
                            (o.loc.y - geo.loc.y) as f32 * sx,
                        );
                        fill_rrect(
                            p,
                            ox,
                            oy,
                            o.size.w as f32 * sx,
                            o.size.h as f32 * sx,
                            2.0,
                            Rgba::hex(0xf5f5f7, 0.92),
                        );
                    }
                    if i == current {
                        stroke_rrect(
                            p,
                            x + 1.0,
                            1.0,
                            tw as f32 - 2.0,
                            th as f32 - 2.0,
                            8.0,
                            2.5,
                            Rgba::hex(0xffffff, 1.0),
                        );
                    }
                    let label = format!("Desktop {}", i + 1);
                    let lw = res.fonts.width(&label, 12.0, Weight::Medium);
                    res.fonts.draw(
                        p,
                        &label,
                        x + (tw as f32 - lw) / 2.0,
                        th as f32 + 18.0,
                        12.0,
                        Weight::Medium,
                        Rgba::hex(0xffffff, 0.95),
                    );
                }
                if ws_count < MAX_DESKTOPS {
                    let px = (plus.loc.x - bar_rect.loc.x) as f32;
                    let py = (plus.loc.y - bar_rect.loc.y) as f32;
                    fill_rrect(p, px, py, 44.0, 44.0, 22.0, Rgba::hex(0xffffff, 0.25));
                    fill_rrect(
                        p,
                        px + 21.0,
                        py + 12.0,
                        2.0,
                        20.0,
                        1.0,
                        Rgba::hex(0xffffff, 1.0),
                    );
                    fill_rrect(
                        p,
                        px + 12.0,
                        py + 21.0,
                        20.0,
                        2.0,
                        1.0,
                        Rgba::hex(0xffffff, 1.0),
                    );
                }
            },
        );
        if let Some(e) = m.bar.element(r, t) {
            out.push(e);
        }

        // title of the hovered window
        if let Some(h) = m.hover.filter(|_| m.closing.is_none()) {
            let item = &m.items[h];
            let rect = lerp(item.from, item.to, t);
            let name = title(&item.win);
            let label_rect = Rectangle::new(
                (
                    rect.loc.x - output_loc.x,
                    rect.loc.y + rect.size.h + 8 - output_loc.y,
                )
                    .into(),
                (rect.size.w.max(120), 28).into(),
            );
            m.labels
                .update(hash_of((&name, label_rect.size.w)), label_rect, |p| {
                    let name = res.fonts.ellipsize(
                        &name,
                        13.0,
                        Weight::Medium,
                        label_rect.size.w as f32 - 24.0,
                    );
                    let w = res.fonts.width(&name, 13.0, Weight::Medium) + 24.0;
                    let x = (label_rect.size.w as f32 - w) / 2.0;
                    fill_rrect(p, x, 0.0, w, 26.0, 13.0, Rgba::hex(0x1c1c1e, 0.85));
                    res.fonts.draw(
                        p,
                        &name,
                        x + 12.0,
                        18.0,
                        13.0,
                        Weight::Medium,
                        Rgba::hex(0xffffff, 1.0),
                    );
                });
            if let Some(e) = m.labels.element(r, 1.0) {
                out.push(e);
            }
        }

        // windows, topmost first
        for (idx, item) in m.items.iter().enumerate().rev() {
            let rect = lerp(item.from, item.to, t);
            let Some(loc) = self.space.element_location(&item.win) else {
                continue;
            };
            let Some(main_surface) = crate::state::surface_of(&item.win) else {
                continue;
            };
            let scale = rect.size.w as f64 / item.from.size.w.max(1) as f64;
            let sc = crate::render::render_scale();
            let origin = (item.from.loc - output_loc).to_f64().to_physical(sc).to_i32_round();
            let shift = (rect.loc - item.from.loc).to_f64().to_physical(sc).to_i32_round();
            let wrap = |e: InnerElement| -> WayhoeElement {
                RelocateRenderElement::from_element(
                    RescaleRenderElement::from_element(e, origin, scale),
                    shift,
                    Relocate::Relative,
                )
                .into()
            };
            if m.hover == Some(idx) && m.closing.is_none() {
                let ring = Rectangle::new(
                    rect.loc - output_loc - Point::from((4, 4)),
                    rect.size + (8, 8).into(),
                );
                out.push(
                    shaders
                        .rrect(ring, 14.0, 3.0, [0.0; 4], theme.accent().arr())
                        .into(),
                );
            }
            let has_deco = deco_h(&item.win) > 0;
            let d = win_data(&item.win);
            if has_deco {
                if let Some(e) = d.deco.memory_element(r, 1.0) {
                    out.push(wrap(InnerElement::from(e)));
                }
            }
            drop(d);
            let render_loc = (loc - item.win.geometry().loc - output_loc).to_f64().to_physical(sc).to_i32_round();
            for e in render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                r,
                &main_surface,
                render_loc,
                sc,
                1.0,
                Kind::Unspecified,
            ) {
                out.push(wrap(InnerElement::from(e)));
            }
            let sh = Rectangle::new(rect.loc - output_loc, rect.size);
            out.push(
                shaders
                    .shadow(sh, 10.0, 24.0, 10.0, [0.0, 0.0, 0.0, 0.35])
                    .into(),
            );
        }
        // dim the desktop behind
        out.push(
            shaders
                .rrect(
                    Rectangle::from_size(geo.size),
                    0.0,
                    0.0,
                    [0.0, 0.0, 0.0, 0.28 * t],
                    [0.0; 4],
                )
                .into(),
        );
    }
}

#[cfg(test)]
mod tests {
    use smithay::utils::Rectangle;
    #[test]
    fn grid_fits_area() {
        let frames = vec![Rectangle::from_size((800, 600).into()); 5];
        let area = Rectangle::new((40, 170).into(), (1840, 850).into());
        for r in super::grid(&frames, area) {
            assert!(area.contains_rect(r), "{r:?} outside");
            assert!((r.size.w as f32 / r.size.h as f32 - 800.0 / 600.0).abs() < 0.05);
        }
    }
}
