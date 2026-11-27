use crate::{grabs::resize_grab, state::ClientState, Wayhoe};
use smithay::{
    backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state},
    delegate_compositor, delegate_shm,
    desktop::{layer_map_for_output, WindowSurfaceType},
    reexports::{
        calloop::Interest,
        wayland_server::{
            protocol::{wl_buffer, wl_surface::WlSurface},
            Client, Resource,
        },
    },
    utils::SERIAL_COUNTER,
    wayland::{
        buffer::BufferHandler,
        compositor::{
            add_blocker, add_pre_commit_hook, get_parent, is_sync_subsurface, with_states,
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            SurfaceAttributes,
        },
        dmabuf::get_dmabuf,
        drm_syncobj::DrmSyncobjCachedState,
        shell::{wlr_layer::LayerSurfaceData, xdg::XdgToplevelSurfaceData},
        shm::{ShmHandler, ShmState},
    },
};

impl CompositorHandler for Wayhoe {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(state) = client.get_data::<ClientState>() {
            return &state.compositor_state;
        }
        // xwayland-satellite and friends always come through our listener,
        // but be defensive rather than panic
        static FALLBACK: std::sync::OnceLock<CompositorClientState> = std::sync::OnceLock::new();
        FALLBACK.get_or_init(CompositorClientState::default)
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        // Hold back commits until the client's GPU work is done (explicit
        // acquire point or implicit dmabuf fence), so half-drawn frames never show.
        // Adapted from Smithay's anvil (MIT).
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            let mut acquire_point = None;
            let dmabuf = with_states(surface, |data| {
                acquire_point.clone_from(
                    &data
                        .cached_state
                        .get::<DrmSyncobjCachedState>()
                        .pending()
                        .acquire_point,
                );
                data.cached_state
                    .get::<SurfaceAttributes>()
                    .pending()
                    .buffer
                    .as_ref()
                    .and_then(|a| match a {
                        BufferAssignment::NewBuffer(b) => get_dmabuf(b).cloned().ok(),
                        _ => None,
                    })
            });
            let Some(dmabuf) = dmabuf else { return };
            let Some(client) = surface.client() else {
                return;
            };
            if let Some(point) = acquire_point {
                if let Ok((blocker, source)) = point.generate_blocker() {
                    let c = client.clone();
                    let ok = state.loop_handle.insert_source(source, move |_, _, data| {
                        let dh = data.display_handle.clone();
                        data.client_compositor_state(&c).blocker_cleared(data, &dh);
                        Ok(())
                    });
                    if ok.is_ok() {
                        add_blocker(surface, blocker);
                        return;
                    }
                }
            }
            if let Ok((blocker, source)) = dmabuf.generate_blocker(Interest::READ) {
                let ok = state.loop_handle.insert_source(source, move |_, _, data| {
                    let dh = data.display_handle.clone();
                    data.client_compositor_state(&client)
                        .blocker_cleared(data, &dh);
                    Ok(())
                });
                if ok.is_ok() {
                    add_blocker(surface, blocker);
                }
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.wake();
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self.window_for_surface(&root) {
                window.on_commit();
            }
        }
        self.toplevel_commit(surface);
        self.popup_commit(surface);
        self.layer_commit(surface);
        resize_grab::handle_commit(&mut self.space, surface);
    }
}

impl Wayhoe {
    fn toplevel_commit(&mut self, surface: &WlSurface) {
        let Some(i) = self.pending.iter().position(|w| {
            w.toplevel()
                .map(|t| t.wl_surface() == surface)
                .unwrap_or(false)
        }) else {
            return;
        };
        let window = self.pending[i].clone();
        let initial_sent = with_states(surface, |s| {
            s.data_map
                .get::<XdgToplevelSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
                .unwrap_or(true)
        });
        if !initial_sent {
            if let Some(t) = window.toplevel() {
                // suggest the remembered size for an app's first window
                let id = crate::state::app_id(&window);
                let first = !self.space.elements().any(|o| crate::state::app_id(o) == id);
                if let Some(f) = self.window_memory.get(&id).filter(|_| first) {
                    let dh = if crate::state::is_ssd(&window) { crate::shell::deco::TITLEBAR_H } else { 0 };
                    t.with_pending_state(|s| {
                        if s.size.is_none() {
                            s.size = Some((f.size.w, f.size.h - dh).into());
                        }
                    });
                }
                t.send_configure();
            }
            return;
        }
        let has_buffer =
            with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false);
        if has_buffer {
            self.pending.remove(i);
            window.on_commit();
            self.place_new_window(&window);
            crate::state::win_data(&window).anim = Some(crate::state::WinAnim::new(crate::state::AnimKind::Open, (0, 0).into()));
            self.focus_window(Some(window), SERIAL_COUNTER.next_serial());
        }
    }

    fn popup_commit(&mut self, surface: &WlSurface) {
        self.popups.commit(surface);
        if let Some(smithay::desktop::PopupKind::Xdg(xdg)) = self.popups.find_popup(surface) {
            if !xdg.is_initial_configure_sent() {
                // the initial configure is always allowed
                let _ = xdg.send_configure();
            }
        }
    }

    fn layer_commit(&mut self, surface: &WlSurface) {
        let Some(output) = self
            .space
            .outputs()
            .find(|o| {
                layer_map_for_output(o)
                    .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                    .is_some()
            })
            .cloned()
        else {
            return;
        };
        let initial_sent = with_states(surface, |s| {
            s.data_map
                .get::<LayerSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
                .unwrap_or(true)
        });
        let mut map = layer_map_for_output(&output);
        map.arrange();
        if !initial_sent {
            if let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL) {
                layer.layer_surface().send_configure();
            }
        }
        drop(map);
        if let Some(s) = super::exclusive_layer_focus(self) {
            if self.focused_surface().as_ref() != Some(&s) {
                self.seat.get_keyboard().unwrap().set_focus(
                    self,
                    Some(s),
                    SERIAL_COUNTER.next_serial(),
                );
            }
        }
    }
}

impl BufferHandler for Wayhoe {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for Wayhoe {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

delegate_compositor!(Wayhoe);
delegate_shm!(Wayhoe);
