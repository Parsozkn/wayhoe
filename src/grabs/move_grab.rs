use crate::{state::win_data, Wayhoe};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::Rectangle;
use smithay::{
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
        GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point},
};

pub struct MoveSurfaceGrab {
    pub start_data: PointerGrabStartData<Wayhoe>,
    pub window: Window,
    pub initial_window_location: Point<i32, Logical>,
    pub snap: Option<Rectangle<i32, Logical>>,
    pub unsnapped: bool,
}

impl MoveSurfaceGrab {
    pub fn new(
        start_data: PointerGrabStartData<Wayhoe>,
        window: Window,
        initial_window_location: Point<i32, Logical>,
    ) -> Self {
        MoveSurfaceGrab {
            start_data,
            window,
            initial_window_location,
            snap: None,
            unsnapped: false,
        }
    }
}

/// Tahoe-style edge tiling target for a pointer position.
pub fn snap_target(
    pos: Point<f64, Logical>,
    screen: Rectangle<i32, Logical>,
    area: Rectangle<i32, Logical>,
) -> Option<Rectangle<i32, Logical>> {
    let (x0, x1) = (screen.loc.x as f64, (screen.loc.x + screen.size.w) as f64);
    let (left, right, top) = (
        pos.x <= x0 + 1.0,
        pos.x >= x1 - 2.0,
        pos.y <= screen.loc.y as f64 + 1.0,
    );
    let corner = pos.y < (area.loc.y + 60) as f64;
    let bottom_corner = pos.y > (area.loc.y + area.size.h - 60) as f64;
    let (hw, hh) = (area.size.w / 2, area.size.h / 2);
    let r = |x, y, w, h| Some(Rectangle::new((x, y).into(), (w, h).into()));
    let a = area;
    match (left, right, top) {
        (true, ..) if corner => r(a.loc.x, a.loc.y, hw, hh),
        (true, ..) if bottom_corner => r(a.loc.x, a.loc.y + hh, hw, a.size.h - hh),
        (true, ..) => r(a.loc.x, a.loc.y, hw, a.size.h),
        (_, true, _) if corner => r(a.loc.x + hw, a.loc.y, a.size.w - hw, hh),
        (_, true, _) if bottom_corner => {
            r(a.loc.x + hw, a.loc.y + hh, a.size.w - hw, a.size.h - hh)
        }
        (_, true, _) => r(a.loc.x + hw, a.loc.y, a.size.w - hw, a.size.h),
        (_, _, true) => Some(a),
        _ => None,
    }
}

impl PointerGrab<Wayhoe> for MoveSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // While the grab is active, no client has pointer focus
        handle.motion(data, None, event);

        let delta = event.location - self.start_data.location;
        // dragging a zoomed/tiled window restores its size under the pointer
        if !self.unsnapped && (delta.x.abs() > 4.0 || delta.y.abs() > 4.0) {
            self.unsnapped = true;
            let (tiled, restore) = {
                let d = win_data(&self.window);
                (d.zoomed || d.snapped, d.restore)
            };
            if let (true, Some(r), Some(frame)) = (tiled, restore, data.frame_of(&self.window)) {
                {
                    let mut d = win_data(&self.window);
                    d.zoomed = false;
                    d.snapped = false;
                }
                if let Some(t) = self.window.toplevel() {
                    t.with_pending_state(|s| s.states.unset(xdg_toplevel::State::Maximized));
                }
                let fx =
                    (self.start_data.location.x - frame.loc.x as f64) / frame.size.w.max(1) as f64;
                let nx = self.start_data.location.x - fx * r.size.w as f64;
                data.set_frame(
                    &self.window,
                    Rectangle::new((nx as i32, frame.loc.y).into(), r.size),
                );
                self.initial_window_location = data
                    .space
                    .element_location(&self.window)
                    .unwrap_or(self.initial_window_location);
            }
        }
        let new_location = self.initial_window_location.to_f64() + delta;
        data.space
            .map_element(self.window.clone(), new_location.to_i32_round(), true);
        self.snap = snap_target(event.location, data.output_geo(), data.usable_area());
        data.ui.snap_preview = self.snap;
    }

    fn relative_motion(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);

        // The button is a button code as defined in the
        // Linux kernel's linux/input-event-codes.h header file, e.g. BTN_LEFT.
        const BTN_LEFT: u32 = 0x110;

        if !handle.current_pressed().contains(&BTN_LEFT) {
            // No more buttons are pressed, release the grab.
            data.ui.snap_preview = None;
            if let Some(rect) = self.snap.take() {
                let full = rect == data.usable_area();
                let frame = data.frame_of(&self.window);
                {
                    let mut d = win_data(&self.window);
                    if !d.zoomed && !d.snapped {
                        d.restore = frame;
                    }
                    d.snapped = !full;
                    d.zoomed = full;
                }
                if full {
                    if let Some(t) = self.window.toplevel() {
                        t.with_pending_state(|s| s.states.set(xdg_toplevel::State::Maximized));
                    }
                }
                data.set_frame(&self.window, rect);
            }
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        details: AxisFrame,
    ) {
        handle.axis(data, details)
    }

    fn frame(&mut self, data: &mut Wayhoe, handle: &mut PointerInnerHandle<'_, Wayhoe>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event)
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event)
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event)
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event)
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event)
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event)
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event)
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut Wayhoe,
        handle: &mut PointerInnerHandle<'_, Wayhoe>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event)
    }

    fn start_data(&self) -> &PointerGrabStartData<Wayhoe> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut Wayhoe) {}
}
