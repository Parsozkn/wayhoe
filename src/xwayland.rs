//! X11 apps. Wayhoe runs Xwayland itself and manages X11 windows with
//! smithay's X11 window manager, so they get the same title bars, shadows,
//! animations and Dock entries as Wayland windows. Without Xwayland it falls
//! back to xwayland-satellite when that is installed.
use smithay::{
    desktop::Window,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::{
        selection::SelectionTarget,
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        xwm::{Reorder, ResizeEdge as X11ResizeEdge, XwmId},
        X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler,
    },
};
use std::{os::fd::OwnedFd, path::Path};

use crate::{state::win_data, Wayhoe};

/// Selection data marker meaning "an X11 app owns this selection".
pub static X11_SELECTION: std::sync::LazyLock<std::sync::Arc<Vec<u8>>> = std::sync::LazyLock::new(|| std::sync::Arc::new(Vec::new()));

fn which(bin: &str) -> Option<std::path::PathBuf> {
    std::env::var_os("PATH")?.to_str()?.split(':').map(|d| Path::new(d).join(bin)).find(|p| p.is_file())
}

/// Starts Xwayland (or xwayland-satellite as a fallback). The display number
/// is known right away for the satellite; for Xwayland it arrives with Ready.
pub fn start(state: &mut Wayhoe) {
    // never hand our clients the host desktop's X server
    std::env::remove_var("DISPLAY");
    if which("Xwayland").is_some() && std::env::var_os("WAYHOE_XWAYLAND_SATELLITE").is_none() {
        match XWayland::spawn(&state.display_handle, None, std::iter::empty::<(String, String)>(), true, std::process::Stdio::null(), std::process::Stdio::null(), |_| ()) {
            Ok((xwayland, client)) => {
                let res = state.loop_handle.insert_source(xwayland, move |event, _, state| match event {
                    XWaylandEvent::Ready { x11_socket, display_number } => {
                        match X11Wm::start_wm(state.loop_handle.clone(), x11_socket, client.clone()) {
                            Ok(wm) => {
                                tracing::info!("Xwayland ready on :{display_number}");
                                state.xwm = Some(wm);
                                state.xdisplay = Some(display_number);
                                std::env::set_var("DISPLAY", format!(":{display_number}"));
                                state.flush_deferred_spawn();
                            }
                            Err(e) => tracing::warn!("X11 window manager failed to start: {e}"),
                        }
                    }
                    XWaylandEvent::Error => {
                        tracing::warn!("Xwayland exited during startup");
                        state.flush_deferred_spawn();
                    }
                });
                match res {
                    Ok(_) => state.xwm_starting = true,
                    Err(e) => tracing::warn!("could not watch Xwayland: {e}"),
                }
                return;
            }
            Err(e) => tracing::warn!("could not start Xwayland: {e}"),
        }
    }
    state.xdisplay = start_satellite(&state.socket_name);
    if let Some(n) = state.xdisplay {
        std::env::set_var("DISPLAY", format!(":{n}"));
    }
}

fn start_satellite(wayland_socket: &std::ffi::OsStr) -> Option<u32> {
    let Some(bin) = which("xwayland-satellite") else {
        tracing::warn!("neither Xwayland nor xwayland-satellite found: X11 apps will not run");
        return None;
    };
    let n = (1..64).find(|n| !Path::new(&format!("/tmp/.X11-unix/X{n}")).exists() && !Path::new(&format!("/tmp/.X{n}-lock")).exists())?;
    match std::process::Command::new(bin).arg(format!(":{n}")).env("WAYLAND_DISPLAY", wayland_socket).env_remove("DISPLAY").spawn() {
        Ok(_) => {
            tracing::info!("xwayland-satellite on :{n}");
            Some(n)
        }
        Err(err) => {
            tracing::warn!("failed to start xwayland-satellite: {err}");
            None
        }
    }
}

impl Wayhoe {
    /// Runs autostart and -c commands (once).
    pub fn flush_deferred_spawn(&mut self) {
        self.xwm_starting = false;
        for cmd in std::mem::take(&mut self.deferred_spawn) {
            crate::shell::apps::spawn(&cmd);
        }
    }

    fn x11_window(&self, s: &X11Surface) -> Option<Window> {
        self.space
            .elements()
            .chain(self.minimized.iter())
            .chain(self.ws_stash.iter().flatten().map(|(w, _)| w))
            .find(|w| w.x11_surface() == Some(s))
            .cloned()
    }

    /// Keeps X11's idea of where its windows are in sync with ours (menus and
    /// tooltips are positioned from it). Called after every frame.
    pub fn sync_x11_positions(&mut self) {
        for w in self.space.elements() {
            if let (Some(x), Some(loc)) = (w.x11_surface(), self.space.element_location(w)) {
                let g = x.geometry();
                if g.loc != loc {
                    let _ = x.configure(Rectangle::new(loc, g.size));
                }
            }
        }
    }

    /// X11 asks to move/resize without a Wayland serial: grab from where the pointer is.
    fn x11_grab_start(&self) -> smithay::input::pointer::GrabStartData<Wayhoe> {
        smithay::input::pointer::GrabStartData { focus: None, button: 0x110, location: self.pointer_pos }
    }

    /// Override-redirect X11 windows (menus, tooltips) under `pos`.
    pub fn x11_popup_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        self.x11_or.iter().rev().find_map(|x| {
            let g = x.geometry();
            if !g.to_f64().contains(pos) {
                return None;
            }
            Some((x.wl_surface()?, g.loc.to_f64()))
        })
    }
}

impl XWaylandShellHandler for Wayhoe {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell
    }

    /// The X11 window's Wayland surface arrived (it may come after the map
    /// request): now keyboard focus can go to a freshly mapped window.
    fn surface_associated(&mut self, _: XwmId, _: WlSurface, surface: X11Surface) {
        let Some(w) = self.x11_window(&surface) else { return };
        if self.space.elements().last() == Some(&w) {
            self.focus_window(Some(w), SERIAL_COUNTER.next_serial());
        }
        self.wake();
    }
}

impl XwmHandler for Wayhoe {
    fn xwm_state(&mut self, _: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("X11 event without a window manager")
    }

    fn new_window(&mut self, _: XwmId, _: X11Surface) {}
    fn new_override_redirect_window(&mut self, _: XwmId, _: X11Surface) {}

    fn map_window_request(&mut self, _: XwmId, surface: X11Surface) {
        if surface.set_mapped(true).is_err() {
            return;
        }
        let window = Window::new_x11_window(surface.clone());
        self.place_new_window(&window);
        if let Some(loc) = self.space.element_location(&window) {
            let _ = surface.configure(Rectangle::new(loc, surface.geometry().size));
        }
        win_data(&window).anim = Some(crate::state::WinAnim::new(crate::state::AnimKind::Open, (0, 0).into()));
        self.focus_window(Some(window), SERIAL_COUNTER.next_serial());
        self.wake();
    }

    fn mapped_override_redirect_window(&mut self, _: XwmId, surface: X11Surface) {
        self.x11_or.retain(|s| s != &surface);
        self.x11_or.push(surface);
        self.wake();
    }

    fn unmapped_window(&mut self, _: XwmId, surface: X11Surface) {
        self.x11_or.retain(|s| s != &surface);
        if let Some(w) = self.x11_window(&surface) {
            self.window_gone(&w);
        }
        if !surface.is_override_redirect() {
            let _ = surface.set_mapped(false);
        }
        self.wake();
    }

    fn destroyed_window(&mut self, _: XwmId, surface: X11Surface) {
        self.x11_or.retain(|s| s != &surface);
        if let Some(w) = self.x11_window(&surface) {
            self.window_gone(&w);
        }
        self.wake();
    }

    fn configure_request(&mut self, _: XwmId, surface: X11Surface, x: Option<i32>, y: Option<i32>, w: Option<u32>, h: Option<u32>, _: Option<Reorder>) {
        let mut g = surface.geometry();
        // position requests are honoured only before we placed the window
        let placed = self.x11_window(&surface).and_then(|win| self.space.element_location(&win));
        if placed.is_none() {
            if let Some(x) = x {
                g.loc.x = x;
            }
            if let Some(y) = y {
                g.loc.y = y;
            }
        } else if let Some(loc) = placed {
            g.loc = loc;
        }
        if let Some(w) = w {
            g.size.w = w as i32;
        }
        if let Some(h) = h {
            g.size.h = h as i32;
        }
        let _ = surface.configure(g);
    }

    fn configure_notify(&mut self, _: XwmId, surface: X11Surface, geometry: Rectangle<i32, Logical>, _: Option<smithay::xwayland::xwm::X11Window>) {
        // override-redirect windows place themselves
        if surface.is_override_redirect() {
            self.wake();
            return;
        }
        let _ = geometry;
    }

    fn resize_request(&mut self, _: XwmId, surface: X11Surface, _button: u32, edge: X11ResizeEdge) {
        if let Some(w) = self.x11_window(&surface) {
            use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge as E;
            let e = match edge {
                X11ResizeEdge::Top => E::Top,
                X11ResizeEdge::Bottom => E::Bottom,
                X11ResizeEdge::Left => E::Left,
                X11ResizeEdge::Right => E::Right,
                X11ResizeEdge::TopLeft => E::TopLeft,
                X11ResizeEdge::TopRight => E::TopRight,
                X11ResizeEdge::BottomLeft => E::BottomLeft,
                X11ResizeEdge::BottomRight => E::BottomRight,
            };
            let start = self.x11_grab_start();
            self.start_resize(w, start, e, SERIAL_COUNTER.next_serial());
        }
    }

    fn move_request(&mut self, _: XwmId, surface: X11Surface, _button: u32) {
        if let Some(w) = self.x11_window(&surface) {
            let start = self.x11_grab_start();
            self.start_move(w, start, SERIAL_COUNTER.next_serial());
        }
    }

    fn maximize_request(&mut self, _: XwmId, surface: X11Surface) {
        if let Some(w) = self.x11_window(&surface) {
            if !win_data(&w).zoomed {
                self.toggle_zoom(&w);
            }
        }
    }

    fn unmaximize_request(&mut self, _: XwmId, surface: X11Surface) {
        if let Some(w) = self.x11_window(&surface) {
            if win_data(&w).zoomed {
                self.toggle_zoom(&w);
            }
        }
    }

    fn fullscreen_request(&mut self, _: XwmId, surface: X11Surface) {
        if let Some(w) = self.x11_window(&surface) {
            if !win_data(&w).fullscreen {
                self.toggle_fullscreen(&w);
            }
        }
    }

    fn unfullscreen_request(&mut self, _: XwmId, surface: X11Surface) {
        if let Some(w) = self.x11_window(&surface) {
            if win_data(&w).fullscreen {
                self.toggle_fullscreen(&w);
            }
        }
    }

    fn minimize_request(&mut self, _: XwmId, surface: X11Surface) {
        if let Some(w) = self.x11_window(&surface) {
            self.minimize(&w);
        }
    }

    // clipboard between X11 and Wayland apps
    fn allow_selection_access(&mut self, _: XwmId, _: SelectionTarget) -> bool {
        true
    }

    fn send_selection(&mut self, _: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        match selection {
            SelectionTarget::Clipboard => {
                let _ = smithay::wayland::selection::data_device::request_data_device_client_selection(&self.seat, mime_type, fd);
            }
            SelectionTarget::Primary => {
                let _ = smithay::wayland::selection::primary_selection::request_primary_client_selection(&self.seat, mime_type, fd);
            }
        }
    }

    fn new_selection(&mut self, _: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        match selection {
            SelectionTarget::Clipboard => smithay::wayland::selection::data_device::set_data_device_selection(&self.display_handle, &self.seat, mime_types, X11_SELECTION.clone()),
            SelectionTarget::Primary => smithay::wayland::selection::primary_selection::set_primary_selection(&self.display_handle, &self.seat, mime_types, X11_SELECTION.clone()),
        }
    }

    fn cleared_selection(&mut self, _: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                if smithay::wayland::selection::data_device::current_data_device_selection_userdata(&self.seat).is_some() {
                    smithay::wayland::selection::data_device::clear_data_device_selection(&self.display_handle, &self.seat);
                }
            }
            SelectionTarget::Primary => {
                if smithay::wayland::selection::primary_selection::current_primary_selection_userdata(&self.seat).is_some() {
                    smithay::wayland::selection::primary_selection::clear_primary_selection(&self.display_handle, &self.seat);
                }
            }
        }
    }
}

smithay::delegate_xwayland_shell!(Wayhoe);
