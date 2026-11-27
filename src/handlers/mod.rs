mod compositor;
mod xdg_shell;

use crate::Wayhoe;

use smithay::{
    backend::{allocator::dmabuf::Dmabuf, renderer::ImportDma},
    delegate_cursor_shape, delegate_data_control, delegate_data_device, delegate_dmabuf,
    delegate_fractional_scale, delegate_keyboard_shortcuts_inhibit, delegate_layer_shell,
    delegate_output, delegate_pointer_constraints, delegate_pointer_gestures,
    delegate_presentation, delegate_primary_selection, delegate_relative_pointer, delegate_seat,
    delegate_single_pixel_buffer, delegate_tablet_manager, delegate_viewporter,
    delegate_xdg_activation, delegate_xdg_decoration,
    desktop::{layer_map_for_output, LayerSurface},
    input::{
        pointer::{CursorImageStatus, PointerHandle},
        Seat, SeatHandler, SeatState,
    },
    output::Output,
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecoMode,
        wayland_server::{
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
            Resource,
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{
        compositor::{get_parent, with_states},
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        fractional_scale::{with_fractional_scale, FractionalScaleHandler},
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState,
            KeyboardShortcutsInhibitor,
        },
        output::OutputHandler,
        pointer_constraints::{with_pointer_constraint, PointerConstraintsHandler},
        selection::{
            data_device::{
                set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
                ServerDndGrabHandler,
            },
            primary_selection::{
                set_primary_focus, PrimarySelectionHandler, PrimarySelectionState,
            },
            wlr_data_control::{DataControlHandler, DataControlState},
            SelectionHandler,
        },
        shell::{
            wlr_layer::{
                Layer, LayerSurface as WlrLayerSurface, WlrLayerShellHandler, WlrLayerShellState,
            },
            xdg::{decoration::XdgDecorationHandler, ToplevelSurface},
        },
        tablet_manager::TabletSeatHandler,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
    },
};

impl SeatHandler for Wayhoe {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Wayhoe> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client.clone());
        set_primary_focus(dh, seat, client);
    }
}
delegate_seat!(Wayhoe);

impl TabletSeatHandler for Wayhoe {}
delegate_tablet_manager!(Wayhoe);
delegate_cursor_shape!(Wayhoe);

impl SelectionHandler for Wayhoe {
    /// bytes of a compositor-owned selection (screenshots to the clipboard)
    type SelectionUserData = std::sync::Arc<Vec<u8>>;

    fn new_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        source: Option<smithay::wayland::selection::SelectionSource>,
        seat: Seat<Self>,
    ) {
        // X11 apps see Wayland copies (their own come back through the xwm)
        if let Some(xwm) = self.xwm.as_mut() {
            let _ = xwm.new_selection(ty, source.as_ref().map(|s| s.mime_types()));
        }
        // remember text copies for the clipboard history; never password-manager secrets
        if ty != smithay::wayland::selection::SelectionTarget::Clipboard {
            return;
        }
        let Some(source) = source else { return };
        let mimes = source.mime_types();
        tracing::debug!("new clipboard selection: {mimes:?}");
        if mimes
            .iter()
            .any(|m| m.contains("passwordManagerHint") || m.contains("secret"))
        {
            return;
        }
        let Some(mime) = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
            .iter()
            .find(|m| mimes.iter().any(|x| x == *m))
        else {
            return;
        };
        let Some(tx) = self.clip_tx.clone() else {
            return;
        };
        let mime = mime.to_string();
        // smithay stores the new selection after this callback returns: read it on idle
        self.loop_handle.insert_idle(move |_state| {
            let Ok((mut rx, wx)) = std::os::unix::net::UnixStream::pair() else {
                return;
            };
            if let Err(e) =
                smithay::wayland::selection::data_device::request_data_device_client_selection(
                    &seat,
                    mime,
                    std::os::fd::OwnedFd::from(wx),
                )
            {
                tracing::debug!("clipboard request failed: {e:?}");
                return;
            }
            std::thread::spawn(move || {
                use std::io::Read;
                let _ = rx.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut buf = vec![];
                let _ = (&mut rx).take(100_001).read_to_end(&mut buf);
                tracing::debug!("clipboard read {} bytes", buf.len());
                if let Ok(text) = String::from_utf8(buf) {
                    let _ = tx.send(text);
                }
            });
        });
    }

    fn send_selection(
        &mut self,
        _ty: smithay::wayland::selection::SelectionTarget,
        _mime_type: String,
        fd: std::os::fd::OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        // a selection owned by an X11 app: let Xwayland write it
        if std::sync::Arc::ptr_eq(user_data, &crate::xwayland::X11_SELECTION) {
            if let Some(xwm) = self.xwm.as_mut() {
                let _ = xwm.send_selection(_ty, _mime_type, fd, self.loop_handle.clone());
            }
            return;
        }
        tracing::debug!("serving compositor selection as {_mime_type} ({} bytes)", user_data.len());
        let data = user_data.clone();
        // a slow reader must not block the compositor
        std::thread::spawn(move || {
            use std::io::Write;
            let mut f = std::fs::File::from(fd);
            let _ = f.write_all(&data);
        });
    }
}

impl DataDeviceHandler for Wayhoe {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}
impl ClientDndGrabHandler for Wayhoe {}
impl ServerDndGrabHandler for Wayhoe {}
delegate_data_device!(Wayhoe);

impl PrimarySelectionHandler for Wayhoe {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}
delegate_primary_selection!(Wayhoe);

impl DataControlHandler for Wayhoe {
    fn data_control_state(&self) -> &DataControlState {
        &self.data_control_state
    }
}
delegate_data_control!(Wayhoe);

impl OutputHandler for Wayhoe {}
delegate_output!(Wayhoe);

impl XdgDecorationHandler for Wayhoe {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        // prefer our own title bar; clients may still ask for client-side
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecoMode::ServerSide));
    }
    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecoMode) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(mode));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecoMode::ServerSide));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}
delegate_xdg_decoration!(Wayhoe);

impl XdgActivationHandler for Wayhoe {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        // only clients that recently had input may hand out tokens
        let Some((serial, seat)) = data.serial else {
            return false;
        };
        let keyboard = self.seat.get_keyboard().unwrap();
        Seat::from_resource(&seat) == Some(self.seat.clone())
            && keyboard
                .last_enter()
                .map(|e| serial.is_no_older_than(&e))
                .unwrap_or(false)
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if data.timestamp.elapsed().as_secs() < 10 {
            if let Some(w) = self.window_for_surface(&surface) {
                self.unminimize(&w);
                self.focus_window(Some(w), SERIAL_COUNTER.next_serial());
            }
        }
    }
}
delegate_xdg_activation!(Wayhoe);

impl KeyboardShortcutsInhibitHandler for Wayhoe {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.keyboard_shortcuts_inhibit_state
    }
    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        inhibitor.activate();
    }
}
delegate_keyboard_shortcuts_inhibit!(Wayhoe);

impl PointerConstraintsHandler for Wayhoe {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer.current_focus().as_ref() == Some(surface) {
            with_pointer_constraint(surface, pointer, |c| {
                if let Some(c) = c {
                    c.activate();
                }
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        if with_pointer_constraint(surface, pointer, |c| c.is_some_and(|c| c.is_active())) {
            if let Some(w) = self.window_for_surface(surface) {
                if let Some(loc) = self.space.element_location(&w) {
                    pointer.set_location((loc - w.geometry().loc).to_f64() + location);
                }
            }
        }
    }
}
delegate_pointer_constraints!(Wayhoe);
delegate_relative_pointer!(Wayhoe);
delegate_pointer_gestures!(Wayhoe);
delegate_viewporter!(Wayhoe);
delegate_presentation!(Wayhoe);
delegate_single_pixel_buffer!(Wayhoe);

impl FractionalScaleHandler for Wayhoe {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let mut root = surface.clone();
        while let Some(p) = get_parent(&root) {
            root = p;
        }
        let scale = self
            .output()
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or(1.0);
        with_states(&surface, |states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
        });
    }
}
delegate_fractional_scale!(Wayhoe);

impl smithay::wayland::drm_syncobj::DrmSyncobjHandler for Wayhoe {
    fn drm_syncobj_state(&mut self) -> Option<&mut smithay::wayland::drm_syncobj::DrmSyncobjState> {
        self.syncobj_state.as_mut()
    }
}
smithay::delegate_drm_syncobj!(Wayhoe);

impl smithay::wayland::idle_inhibit::IdleInhibitHandler for Wayhoe {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.insert(surface);
    }
    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.remove(&surface);
    }
}
smithay::delegate_idle_inhibit!(Wayhoe);

impl smithay::wayland::idle_notify::IdleNotifierHandler for Wayhoe {
    fn idle_notifier_state(
        &mut self,
    ) -> &mut smithay::wayland::idle_notify::IdleNotifierState<Self> {
        &mut self.idle_notifier
    }
}
smithay::delegate_idle_notify!(Wayhoe);

impl DmabufHandler for Wayhoe {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        let ok = self
            .backend
            .renderer()
            .map(|r| r.import_dmabuf(&dmabuf, None).is_ok())
            .unwrap_or(false);
        if ok {
            let _ = notifier.successful::<Wayhoe>();
        } else {
            notifier.failed();
        }
    }
}
delegate_dmabuf!(Wayhoe);

impl WlrLayerShellHandler for Wayhoe {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let Some(output) = output
            .as_ref()
            .and_then(Output::from_resource)
            .or_else(|| self.output())
        else {
            surface.send_close();
            return;
        };
        let mut map = layer_map_for_output(&output);
        if let Err(err) = map.map_layer(&LayerSurface::new(surface, namespace)) {
            tracing::warn!("failed to map layer surface: {err}");
        }
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        for o in outputs {
            let mut map = layer_map_for_output(&o);
            let found = map
                .layers()
                .find(|l| l.layer_surface() == &surface)
                .cloned();
            if let Some(l) = found {
                map.unmap_layer(&l);
            }
        }
        if self.focused_surface().as_ref() == Some(surface.wl_surface()) {
            self.focus_top();
        }
    }
}
delegate_layer_shell!(Wayhoe);

/// Keyboard-exclusive layer surfaces (launchers, lock screens) take focus.
pub fn exclusive_layer_focus(state: &Wayhoe) -> Option<WlSurface> {
    use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, LayerSurfaceCachedState};
    let o = state.output()?;
    let map = layer_map_for_output(&o);
    for l in [Layer::Overlay, Layer::Top] {
        for layer in map.layers_on(l) {
            let excl = with_states(layer.wl_surface(), |s| {
                s.cached_state
                    .get::<LayerSurfaceCachedState>()
                    .current()
                    .keyboard_interactivity
                    == KeyboardInteractivity::Exclusive
            });
            if excl {
                return Some(layer.wl_surface().clone());
            }
        }
    }
    None
}
