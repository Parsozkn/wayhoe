use smithay::{
    delegate_xdg_shell,
    desktop::{
        find_popup_root_surface, get_popup_toplevel_coords, PopupKeyboardGrab, PopupKind,
        PopupPointerGrab, PopupUngrabStrategy, Window,
    },
    input::{
        pointer::{Focus, GrabStartData as PointerGrabStartData},
        Seat,
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            protocol::{wl_output::WlOutput, wl_seat, wl_surface::WlSurface},
            Resource,
        },
    },
    utils::{Rectangle, Serial},
    wayland::shell::xdg::{
        PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    },
};

use crate::{
    grabs::{MoveSurfaceGrab, ResizeSurfaceGrab},
    state::win_data,
    Wayhoe,
};

impl XdgShellHandler for Wayhoe {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        // mapped on its first buffer commit (see toplevel_commit)
        self.pending.push(Window::new_wayland_window(surface));
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let is = |w: &Window| w.toplevel().map(|t| t == &surface).unwrap_or(false);
        self.pending.retain(|w| !is(w));
        let found = self.space.elements().chain(self.minimized.iter()).chain(self.ws_stash.iter().flatten().map(|(w, _)| w)).find(|w| is(w)).cloned();
        if let Some(w) = found {
            self.window_gone(&w);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        let _ = self.popups.track_popup(PopupKind::Xdg(surface));
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let seat = Seat::from_resource(&seat).unwrap();
        if let Some(start_data) = check_grab(&seat, surface.wl_surface(), serial) {
            if let Some(window) = self.window_for_surface(surface.wl_surface()) {
                self.start_move(window, start_data, serial);
            }
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: wl_seat::WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let seat = Seat::from_resource(&seat).unwrap();
        if let Some(start_data) = check_grab(&seat, surface.wl_surface(), serial) {
            if let Some(window) = self.window_for_surface(surface.wl_surface()) {
                self.start_resize(window, start_data, edges, serial);
            }
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(w) = self.window_for_surface(surface.wl_surface()) {
            if !win_data(&w).zoomed && self.space.element_location(&w).is_some() {
                self.toggle_zoom(&w);
            }
        }
        surface.send_configure();
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(w) = self.window_for_surface(surface.wl_surface()) {
            if win_data(&w).zoomed {
                self.toggle_zoom(&w);
            }
        }
        surface.send_configure();
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        match self.window_for_surface(surface.wl_surface()) {
            Some(w) if self.space.element_location(&w).is_some() => {
                if !win_data(&w).fullscreen {
                    self.toggle_fullscreen(&w);
                }
            }
            _ => {
                // not mapped yet: start fullscreen
                let geo = self.output_geo();
                surface.with_pending_state(|s| {
                    s.states.set(xdg_toplevel::State::Fullscreen);
                    s.size = Some(geo.size);
                });
                if let Some(w) = self.window_for_surface(surface.wl_surface()) {
                    win_data(&w).fullscreen = true;
                }
                if surface.is_initial_configure_sent() {
                    surface.send_pending_configure();
                }
            }
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(w) = self.window_for_surface(surface.wl_surface()) {
            if win_data(&w).fullscreen {
                self.toggle_fullscreen(&w);
            }
        }
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(w) = self.window_for_surface(surface.wl_surface()) {
            if self.space.element_location(&w).is_some() {
                self.minimize(&w);
            }
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let seat: Seat<Wayhoe> = Seat::from_resource(&seat).unwrap();
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let Ok(mut grab) = self.popups.grab_popup::<Wayhoe>(root, kind, &seat, serial) else {
            return;
        };
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial)
                    || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial)
                    || pointer.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial())))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
    }
}

delegate_xdg_shell!(Wayhoe);

fn check_grab(
    seat: &Seat<Wayhoe>,
    surface: &WlSurface,
    serial: Serial,
) -> Option<PointerGrabStartData<Wayhoe>> {
    let pointer = seat.get_pointer()?;
    if !pointer.has_grab(serial) {
        return None;
    }
    let start_data = pointer.grab_start_data()?;
    let (focus, _) = start_data.focus.as_ref()?;
    if !focus.id().same_client_as(&surface.id()) {
        return None;
    }
    Some(start_data)
}

impl Wayhoe {
    /// A window went away (xdg toplevel destroyed, X11 window unmapped).
    pub fn window_gone(&mut self, w: &Window) {
        let was_focused = self.focused_window().as_ref() == Some(w);
        self.minimized.retain(|m| m != w);
        if self.space.element_location(w).is_some() {
            self.start_ghost(w);
            let plain = {
                let d = win_data(w);
                !(d.zoomed || d.snapped || d.fullscreen)
            };
            if let (true, Some(frame)) = (plain, self.frame_of(w)) {
                let id = crate::state::app_id(w);
                self.window_memory.remember(&id, frame);
            }
            self.space.unmap_elem(w);
        }
        if self.ws_stash.iter().flatten().any(|(o, _)| o == w) {
            self.forget_window(w);
        }
        if was_focused {
            self.focus_top();
        }
    }

    pub fn start_move(
        &mut self,
        window: Window,
        start_data: PointerGrabStartData<Wayhoe>,
        serial: Serial,
    ) {
        if win_data(&window).fullscreen {
            return;
        }
        let Some(loc) = self.space.element_location(&window) else {
            return;
        };
        let pointer = self.seat.get_pointer().unwrap();
        pointer.set_grab(
            self,
            MoveSurfaceGrab::new(start_data, window, loc),
            serial,
            Focus::Clear,
        );
    }

    pub fn start_resize(
        &mut self,
        window: Window,
        start_data: PointerGrabStartData<Wayhoe>,
        edges: xdg_toplevel::ResizeEdge,
        serial: Serial,
    ) {
        if win_data(&window).fullscreen {
            return;
        }
        let Some(loc) = self.space.element_location(&window) else {
            return;
        };
        {
            let mut d = win_data(&window);
            d.zoomed = false;
            d.snapped = false;
        }
        let size = window.geometry().size;
        if let Some(t) = window.toplevel() {
            t.with_pending_state(|s| {
                s.states.set(xdg_toplevel::State::Resizing);
                s.states.unset(xdg_toplevel::State::Maximized);
            });
            t.send_pending_configure();
        }
        let grab =
            ResizeSurfaceGrab::start(start_data, window, edges.into(), Rectangle::new(loc, size));
        let pointer = self.seat.get_pointer().unwrap();
        pointer.set_grab(self, grab, serial, Focus::Clear);
    }

    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else {
            return;
        };
        let Some(window) = self.window_for_surface(&root) else {
            return;
        };
        let Some(window_loc) = self.space.element_location(&window) else {
            return;
        };
        let mut target = self.output_geo();
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        target.loc -= window_loc;
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}
