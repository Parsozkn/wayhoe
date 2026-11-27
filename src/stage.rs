//! Stage Manager: the focused app's windows stay on stage, every other app
//! becomes a small tilted-free thumbnail in a strip on the left. Clicking a
//! thumbnail brings that app on stage.
use smithay::{
    desktop::Window,
    utils::{Logical, Point, Rectangle},
};
use std::time::Instant;

use crate::{
    state::{app_id, win_data},
    Wayhoe,
};

pub const STRIP_W: i32 = 200;
const THUMB: (i32, i32) = (160, 112);
const GAP: i32 = 34;
const MAX_GROUPS: usize = 6;

impl Wayhoe {
    /// The app on stage: the focused window's, else the topmost one's.
    pub fn stage_app(&self) -> Option<String> {
        self.focused_window().or_else(|| self.space.elements().last().cloned()).map(|w| app_id(&w))
    }

    /// Strip slots: (app id, its top window, thumbnail rect), most recent first.
    pub fn stage_slots(&self) -> Vec<(String, Window, Rectangle<i32, Logical>)> {
        let Some(stage) = self.stage_app() else { return vec![] };
        let mut groups: Vec<(String, Window)> = vec![];
        for w in self.space.elements().rev() {
            let id = app_id(w);
            if id != stage && !groups.iter().any(|(g, _)| *g == id) {
                groups.push((id, w.clone()));
            }
        }
        groups.truncate(MAX_GROUPS);
        let area = self.usable_area();
        let total = groups.len() as i32 * (THUMB.1 + GAP) - GAP;
        let top = area.loc.y + (area.size.h - total).max(0) / 2;
        groups
            .into_iter()
            .enumerate()
            .map(|(i, (id, w))| {
                let r = Rectangle::new((area.loc.x + (STRIP_W - THUMB.0) / 2, top + i as i32 * (THUMB.1 + GAP)).into(), THUMB.into());
                (id, w, r)
            })
            .collect()
    }

    /// Is `w` shown as a thumbnail (not on stage)?
    pub fn in_strip(&self, w: &Window) -> bool {
        self.stage_manager && self.stage_app().map(|s| app_id(w) != s).unwrap_or(false)
    }

    /// Per-window thumbnail transform for this frame: (progress 0..1, scale,
    /// thumbnail center). None = drawn normally. Hidden windows of a group
    /// (not its top one) return Some with progress 1 but are skipped by the caller.
    pub fn stage_transform(&self, w: &Window, slots: &[(String, Window, Rectangle<i32, Logical>)]) -> Option<(f64, f64, Point<i32, Logical>)> {
        // read everything that borrows the window data before borrowing it
        let want = self.in_strip(w);
        let frame = self.frame_of(w)?;
        let id = app_id(w);
        let mut d = win_data(w);
        if d.in_strip != want {
            d.in_strip = want;
            d.strip_since = Some(Instant::now());
        }
        let t = d.strip_since.map(|s| crate::shell::spring(s.elapsed().as_secs_f32()) as f64).unwrap_or(1.0).min(1.0);
        if d.strip_since.map(|s| s.elapsed().as_secs_f32() > crate::shell::SPRING_SECS).unwrap_or(false) {
            d.strip_since = None;
        }
        let k = if want { t } else { 1.0 - t };
        if k <= 0.001 {
            return None;
        }
        // a window leaving the strip animates back from its group's slot
        let slot = slots.iter().find(|(g, _, _)| *g == id).map(|s| s.2).or(d.last_slot)?;
        d.last_slot = Some(slot);
        let s = (slot.size.w as f64 / frame.size.w as f64).min(slot.size.h as f64 / frame.size.h as f64);
        let scale = 1.0 + (s - 1.0) * k;
        let center = Point::from((slot.loc.x + slot.size.w / 2, slot.loc.y + slot.size.h / 2));
        Some((k, scale, center))
    }

    pub fn stage_animating(&self) -> bool {
        self.stage_manager_anim.map(|t| t.elapsed().as_secs_f32() < crate::shell::SPRING_SECS).unwrap_or(false)
            || self.space.elements().any(|w| win_data(w).strip_since.is_some())
    }

    /// A click in the strip: bring that app on stage. True if consumed.
    pub fn stage_press(&mut self, pos: Point<f64, Logical>) -> bool {
        if !self.stage_manager {
            return false;
        }
        let hit = self.stage_slots().into_iter().find(|(_, _, r)| r.to_f64().contains(pos));
        match hit {
            Some((id, w, _)) => {
                // raise all of the app's windows, its top one last
                for o in self.windows_of_app(&id) {
                    self.space.raise_element(&o, false);
                }
                self.space.raise_element(&w, true);
                self.focus_window(Some(w), smithay::utils::SERIAL_COUNTER.next_serial());
                self.wake();
                true
            }
            None => false,
        }
    }

    pub fn toggle_stage_manager(&mut self) {
        self.stage_manager = !self.stage_manager;
        self.stage_manager_anim = Some(Instant::now());
        self.wake();
    }
}
