//! TTY backend: libseat session, DRM/KMS outputs, GBM buffers, libinput.
//! Adapted from Smithay's anvil (MIT), reduced to a single render GPU.
use std::{collections::HashMap, path::Path, time::Duration};

use smithay::{
    backend::{
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            compositor::FrameFlags,
            exporter::gbm::GbmFramebufferExporter,
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, NodeType,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{gles::GlesRenderer, ImportDma, ImportEgl, ImportMemWl},
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{all_gpus, primary_gpu, UdevBackend, UdevEvent},
    },
    output::{Mode as WlMode, Output, PhysicalProperties},
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            RegistrationToken,
        },
        drm::{
            control::{connector, crtc, Device as _, ModeTypeFlags},
            Device as _,
        },
        input::{DeviceCapability, Libinput},
        rustix::fs::OFlags,
        wayland_server::backend::GlobalId,
    },
    utils::DeviceFd,
    wayland::dmabuf::DmabufFeedbackBuilder,
};
use tracing::{error, info, warn};

use crate::{backend::Backend, render::WayhoeElement, Wayhoe};

type Alloc = GbmAllocator<DrmDeviceFd>;
type Exporter = GbmFramebufferExporter<DrmDeviceFd>;
type Manager = DrmOutputManager<Alloc, Exporter, (), DrmDeviceFd>;
type Out = DrmOutput<Alloc, Exporter, (), DrmDeviceFd>;

const FORMATS: &[Fourcc] = &[Fourcc::Abgr8888, Fourcc::Argb8888];

struct Surface {
    output: Output,
    drm: Out,
    connector: connector::Handle,
    global: GlobalId,
    modes: Vec<smithay::reexports::drm::control::Mode>,
    mode: smithay::reexports::drm::control::Mode,
    /// no frame queued and nothing to draw: waits for `wake`
    idle: bool,
}

/// Config mode if it exists, else the preferred size at its highest refresh rate.
fn pick_mode(
    modes: &[smithay::reexports::drm::control::Mode],
    conf: Option<&crate::config::OutputConfig>,
) -> smithay::reexports::drm::control::Mode {
    let preferred = modes
        .iter()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
        .copied()
        .unwrap_or(modes[0]);
    let (w, h, hz) =
        conf.and_then(|c| c.parse_mode())
            .unwrap_or((preferred.size().0, preferred.size().1, None));
    let same: Vec<_> = modes
        .iter()
        .filter(|m| m.size() == (w, h))
        .copied()
        .collect();
    if same.is_empty() {
        tracing::warn!("mode {w}x{h} not available, using preferred");
        return preferred;
    }
    match hz {
        Some(r) => *same
            .iter()
            .min_by_key(|m| (m.vrefresh() as i64 - r as i64).abs())
            .unwrap(),
        None => *same.iter().max_by_key(|m| m.vrefresh()).unwrap(),
    }
}

fn mode_name(m: &smithay::reexports::drm::control::Mode) -> String {
    format!("{}x{}@{}", m.size().0, m.size().1, m.vrefresh())
}

struct Device {
    manager: Manager,
    surfaces: HashMap<crtc::Handle, Surface>,
    _token: RegistrationToken,
}

pub struct UdevData {
    pub session: LibSeatSession,
    pub primary: DrmNode,
    pub renderer: Option<GlesRenderer>,
    devices: HashMap<DrmNode, Device>,
    libinput: Libinput,
}

impl UdevData {
    pub fn change_vt(&mut self, vt: i32) {
        if let Err(err) = self.session.change_vt(vt) {
            warn!("VT switch failed: {err}");
        }
    }
}

pub fn init(state: &mut Wayhoe) -> Result<(), Box<dyn std::error::Error>> {
    let handle = state.loop_handle.clone();
    let (session, notifier) = LibSeatSession::new()
        .map_err(|e| format!("could not open a seat session (is seatd/logind running?): {e}"))?;
    let seat = session.seat();

    let primary = std::env::var("WAYHOE_DRM_DEVICE")
        .ok()
        .and_then(|p| DrmNode::from_path(p).ok())
        .or_else(|| {
            primary_gpu(&seat).ok().flatten().and_then(|p| {
                DrmNode::from_path(p)
                    .ok()?
                    .node_with_type(NodeType::Render)?
                    .ok()
            })
        })
        .or_else(|| {
            all_gpus(&seat)
                .ok()?
                .into_iter()
                .find_map(|p| DrmNode::from_path(p).ok())
        })
        .ok_or("no GPU found")?;
    info!("primary GPU: {primary}");

    let mut libinput =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput
        .udev_assign_seat(&seat)
        .map_err(|_| "libinput: failed to assign seat")?;
    let udev = UdevBackend::new(&seat)?;

    state.backend = Backend::Udev(UdevData {
        session,
        primary,
        renderer: None,
        devices: HashMap::new(),
        libinput: libinput.clone(),
    });

    for (dev_id, path) in udev.device_list() {
        match DrmNode::from_dev_id(dev_id) {
            Ok(node) => {
                if let Err(err) = state.device_added(node, path) {
                    warn!("skipping {}: {err}", path.display());
                }
            }
            Err(err) => warn!("bad DRM node: {err}"),
        }
    }

    // client buffer import paths
    let dh = state.display_handle.clone();
    let Backend::Udev(u) = &mut state.backend else {
        unreachable!()
    };
    let renderer = u
        .renderer
        .as_mut()
        .ok_or("no usable GPU could be initialized")?;
    if renderer.bind_wl_display(&dh).is_ok() {
        info!("EGL hardware acceleration enabled");
    }
    let formats = renderer.dmabuf_formats();
    let shm = renderer.shm_formats();
    let feedback = DmabufFeedbackBuilder::new(u.primary.dev_id(), formats.clone()).build()?;
    state.dmabuf_global = Some(
        state
            .dmabuf_state
            .create_global_with_default_feedback::<Wayhoe>(&dh, &feedback),
    );
    state.shm_state.update_formats(shm);
    // explicit sync (wp_linux_drm_syncobj): needed for flicker-free NVIDIA clients
    let primary_fd = u
        .devices
        .values()
        .next()
        .map(|d| d.manager.device().device_fd().clone());
    if let Some(fd) = primary_fd {
        if smithay::wayland::drm_syncobj::supports_syncobj_eventfd(&fd) {
            state.syncobj_state =
                Some(smithay::wayland::drm_syncobj::DrmSyncobjState::new::<Wayhoe>(&dh, fd));
            info!("explicit sync enabled");
        }
    }

    let input_backend = LibinputInputBackend::new(libinput.clone());
    handle.insert_source(input_backend, |mut event, _, state| {
        if let InputEvent::DeviceAdded { device } = &mut event {
            if device.config_tap_finger_count() > 0 {
                let _ = device.config_tap_set_enabled(state.config.tap_to_click);
            }
            if device.config_scroll_has_natural_scroll() {
                let _ =
                    device.config_scroll_set_natural_scroll_enabled(state.config.natural_scroll);
            }
            if device.has_capability(DeviceCapability::Pointer) {
                let _ = device.config_dwt_set_enabled(true);
            }
        }
        state.process_input_event(event);
    })?;

    handle.insert_source(notifier, move |event, _, state| match event {
        SessionEvent::PauseSession => {
            info!("session paused");
            if let Backend::Udev(u) = &mut state.backend {
                u.libinput.suspend();
                for d in u.devices.values_mut() {
                    d.manager.pause();
                }
            }
        }
        SessionEvent::ActivateSession => {
            info!("session resumed");
            let mut todo = vec![];
            if let Backend::Udev(u) = &mut state.backend {
                if u.libinput.resume().is_err() {
                    error!("failed to resume libinput");
                }
                for (node, d) in u.devices.iter_mut() {
                    if let Err(err) = d.manager.activate(false) {
                        error!("failed to activate DRM device: {err}");
                    }
                    todo.extend(d.surfaces.keys().map(|c| (*node, *c)));
                }
            }
            for (node, crtc) in todo {
                state
                    .loop_handle
                    .insert_idle(move |state| state.render_surface(node, crtc));
            }
        }
    })?;

    handle.insert_source(udev, |event, _, state| match event {
        UdevEvent::Added { device_id, path } => {
            if let Ok(node) = DrmNode::from_dev_id(device_id) {
                if let Err(err) = state.device_added(node, &path) {
                    warn!("skipping {}: {err}", path.display());
                }
            }
        }
        UdevEvent::Changed { device_id } => {
            if let Ok(node) = DrmNode::from_dev_id(device_id) {
                state.device_changed(node);
            }
        }
        UdevEvent::Removed { device_id } => {
            if let Ok(node) = DrmNode::from_dev_id(device_id) {
                state.device_removed(node);
            }
        }
    })?;
    Ok(())
}

impl Wayhoe {
    fn udev(&mut self) -> Option<&mut UdevData> {
        match &mut self.backend {
            Backend::Udev(u) => Some(u),
            _ => None,
        }
    }

    fn device_added(
        &mut self,
        node: DrmNode,
        path: &Path,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let handle = self.loop_handle.clone();
        let u = self.udev().ok_or("not udev")?;
        let fd = u.session.open(
            path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )?;
        let fd = DrmDeviceFd::new(DeviceFd::from(fd));
        let (drm, notifier) = DrmDevice::new(fd.clone(), true)?;
        let gbm = GbmDevice::new(fd)?;

        let display = unsafe { EGLDisplay::new(gbm.clone())? };
        let egl_device = EGLDevice::device_for_display(&display)?;
        let render_node = egl_device
            .try_get_render_node()
            .ok()
            .flatten()
            .unwrap_or(node);
        // shortcut: one render GPU only; displays on other GPUs are ignored (upgrade with MultiRenderer for hybrid laptops)
        if u.renderer.is_some() && render_node != u.primary {
            return Err(format!("{node} is not the primary GPU").into());
        }
        if u.renderer.is_none() {
            let ctx = EGLContext::new(&display)?;
            u.renderer = Some(unsafe { GlesRenderer::new(ctx)? });
            u.primary = render_node;
        }
        let renderer = u.renderer.as_mut().unwrap();
        let render_formats = renderer.egl_context().dmabuf_render_formats().clone();

        let token =
            handle.insert_source(
                notifier,
                move |event, _meta, state: &mut Wayhoe| match event {
                    DrmEvent::VBlank(crtc) => state.frame_finish(node, crtc),
                    DrmEvent::Error(err) => error!("DRM error: {err:?}"),
                },
            )?;

        let allocator = GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        );
        let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(render_node));
        let manager = DrmOutputManager::new(
            drm,
            allocator,
            exporter,
            Some(gbm),
            FORMATS.iter().copied(),
            render_formats,
        );
        u.devices.insert(
            node,
            Device {
                manager,
                surfaces: HashMap::new(),
                _token: token,
            },
        );
        self.device_changed(node);
        Ok(())
    }

    fn device_changed(&mut self, node: DrmNode) {
        let Some(u) = self.udev() else { return };
        let Some(dev) = u.devices.get(&node) else {
            return;
        };
        let drm = dev.manager.device();
        let Ok(res) = drm.resource_handles() else {
            return;
        };
        let connected: Vec<connector::Info> = res
            .connectors()
            .iter()
            .filter_map(|c| drm.get_connector(*c, false).ok())
            .filter(|c| c.state() == connector::State::Connected && !c.modes().is_empty())
            .collect();
        let gone: Vec<crtc::Handle> = dev
            .surfaces
            .iter()
            .filter(|(_, s)| !connected.iter().any(|c| c.handle() == s.connector))
            .map(|(crtc, _)| *crtc)
            .collect();
        let mut used: Vec<crtc::Handle> = dev
            .surfaces
            .keys()
            .copied()
            .filter(|c| !gone.contains(c))
            .collect();
        let mut new = vec![];
        for conn in &connected {
            if dev.surfaces.values().any(|s| s.connector == conn.handle()) {
                continue;
            }
            let crtc = conn
                .encoders()
                .iter()
                .filter_map(|e| drm.get_encoder(*e).ok())
                .flat_map(|e| res.filter_crtcs(e.possible_crtcs()))
                .find(|c| !used.contains(c));
            if let Some(crtc) = crtc {
                used.push(crtc);
                new.push((conn.clone(), crtc));
            }
        }
        for crtc in gone {
            self.connector_disconnected(node, crtc);
        }
        for (conn, crtc) in new {
            self.connector_connected(node, conn, crtc);
        }
    }

    fn connector_connected(&mut self, node: DrmNode, conn: connector::Info, crtc: crtc::Handle) {
        let x = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .map(|g| g.loc.x + g.size.w)
            .max()
            .unwrap_or(0);
        let dh = self.display_handle.clone();
        let name = format!("{}-{}", conn.interface().as_str(), conn.interface_id());
        let conf = self.config.outputs.iter().find(|o| o.name == name).cloned();
        if conf.as_ref().map(|c| !c.enabled).unwrap_or(false) {
            info!("output {name} disabled in config");
            return;
        }
        let x = conf.as_ref().and_then(|c| c.x).unwrap_or(x);
        let y = conf.as_ref().and_then(|c| c.y).unwrap_or(0);
        let Some(u) = self.udev() else { return };
        let Some(dev) = u.devices.get_mut(&node) else {
            return;
        };
        let Some(renderer) = u.renderer.as_mut() else {
            return;
        };
        let mode = pick_mode(conn.modes(), conf.as_ref());
        let wl_mode = WlMode::from(mode);
        let (pw, ph) = conn.size().unwrap_or((0, 0));
        let output = Output::new(
            name.clone(),
            PhysicalProperties {
                size: (pw as i32, ph as i32).into(),
                subpixel: conn.subpixel().into(),
                make: "Unknown".into(),
                model: name.clone(),
            },
        );
        let global = output.create_global::<Wayhoe>(&dh);
        output.set_preferred(wl_mode);
        let scale = smithay::output::Scale::Fractional(conf.as_ref().and_then(|c| c.scale).filter(|s| (0.5..=4.0).contains(s)).unwrap_or(1.0));
        output.change_current_state(Some(wl_mode), None, Some(scale), Some((x, y).into()));

        let drm = dev.manager.device();
        let mut planes = match drm.planes(&crtc) {
            Ok(p) => p,
            Err(err) => {
                warn!("{name}: no planes: {err}");
                return;
            }
        };
        let nvidia = drm
            .get_driver()
            .map(|d| d.name().to_string_lossy().to_lowercase().contains("nvidia"))
            .unwrap_or(false);
        if nvidia {
            // overlay planes are unreliable on the NVIDIA driver
            planes.overlay.clear();
        }
        let drm_out = match dev.manager.initialize_output::<_, WayhoeElement>(
            crtc,
            mode,
            &[conn.handle()],
            &output,
            Some(planes),
            renderer,
            &DrmOutputRenderElements::default(),
        ) {
            Ok(o) => o,
            Err(err) => {
                warn!("{name}: failed to initialize output: {err}");
                return;
            }
        };
        info!(
            "output {name}: {}x{}@{}",
            wl_mode.size.w,
            wl_mode.size.h,
            wl_mode.refresh as f32 / 1000.0
        );
        dev.surfaces.insert(
            crtc,
            Surface {
                output: output.clone(),
                drm: drm_out,
                connector: conn.handle(),
                global,
                modes: conn.modes().to_vec(),
                mode,
                idle: false,
            },
        );
        let first = self.space.outputs().next().is_none();
        self.space.map_output(&output, (x, y));
        if first {
            let c = (wl_mode.size.w as f64 / 2.0, wl_mode.size.h as f64 / 2.0);
            self.seat.get_pointer().unwrap().set_location(c.into());
        }
        self.on_output_resized();
        self.loop_handle
            .insert_idle(move |state| state.render_surface(node, crtc));
    }

    /// Re-applies `[[outputs]]` modes and positions (live, after a config reload).
    pub fn apply_output_config(&mut self) {
        let outputs = self.config.outputs.clone();
        let mut moved = vec![];
        if let Some(u) = self.udev() {
            let Some(renderer) = u.renderer.as_mut() else {
                return;
            };
            for dev in u.devices.values_mut() {
                for s in dev.surfaces.values_mut() {
                    let conf = outputs.iter().find(|o| o.name == s.output.name());
                    let want = pick_mode(&s.modes, conf);
                    if want != s.mode {
                        match s.drm.use_mode::<_, WayhoeElement>(
                            want,
                            renderer,
                            &DrmOutputRenderElements::default(),
                        ) {
                            Ok(()) => {
                                s.mode = want;
                                s.output.change_current_state(
                                    Some(WlMode::from(want)),
                                    None,
                                    None,
                                    None,
                                );
                                info!("{}: now {}", s.output.name(), mode_name(&want));
                            }
                            Err(e) => warn!("{}: mode change failed: {e}", s.output.name()),
                        }
                    }
                    if let Some(c) = conf {
                        let sc = c.scale.filter(|s| (0.5..=4.0).contains(s)).unwrap_or(1.0);
                        s.output.change_current_state(None, None, Some(smithay::output::Scale::Fractional(sc)), None);
                        if let (Some(x), Some(y)) = (c.x, c.y) {
                            moved.push((s.output.clone(), (x, y)));
                        }
                    }
                }
            }
        }
        for (o, pos) in moved {
            o.change_current_state(None, None, None, Some(pos.into()));
            self.space.map_output(&o, pos);
        }
        self.on_output_resized();
    }

    /// `wayhoe msg outputs`: name, current mode and available modes.
    pub fn describe_outputs(&mut self) -> String {
        let Some(u) = self.udev() else {
            return String::new();
        };
        let mut lines = vec![];
        for dev in u.devices.values() {
            for s in dev.surfaces.values() {
                let mut all: Vec<String> = s.modes.iter().map(mode_name).collect();
                all.dedup();
                lines.push(format!(
                    "{} {} [{}]",
                    s.output.name(),
                    mode_name(&s.mode),
                    all.join(" ")
                ));
            }
        }
        lines.join("\\n")
    }

    fn connector_disconnected(&mut self, node: DrmNode, crtc: crtc::Handle) {
        let dh = self.display_handle.clone();
        let Some(u) = self.udev() else { return };
        let Some(s) = u
            .devices
            .get_mut(&node)
            .and_then(|d| d.surfaces.remove(&crtc))
        else {
            return;
        };
        dh.remove_global::<Wayhoe>(s.global);
        self.space.unmap_output(&s.output);
        self.on_output_resized();
    }

    fn device_removed(&mut self, node: DrmNode) {
        let crtcs: Vec<crtc::Handle> = self
            .udev()
            .and_then(|u| u.devices.get(&node))
            .map(|d| d.surfaces.keys().copied().collect())
            .unwrap_or_default();
        for c in crtcs {
            self.connector_disconnected(node, c);
        }
        if let Some(u) = self.udev() {
            u.devices.remove(&node);
        }
    }

    fn frame_finish(&mut self, node: DrmNode, crtc: crtc::Handle) {
        let Some(u) = self.udev() else { return };
        let Some(s) = u
            .devices
            .get_mut(&node)
            .and_then(|d| d.surfaces.get_mut(&crtc))
        else {
            return;
        };
        if let Err(err) = s.drm.frame_submitted() {
            warn!("frame_submitted: {err}");
        }
        let output = s.output.clone();
        if self.needs_render(&output) {
            self.render_surface(node, crtc);
        } else if let Some(s) = self.udev().and_then(|u| u.devices.get_mut(&node)).and_then(|d| d.surfaces.get_mut(&crtc)) {
            s.idle = true;
        }
    }

    fn schedule_retry(&mut self, node: DrmNode, crtc: crtc::Handle) {
        let _ = self.loop_handle.insert_source(
            Timer::from_duration(Duration::from_millis(16)),
            move |_, _, state| {
                state.render_surface(node, crtc);
                TimeoutAction::Drop
            },
        );
    }

    /// Restart rendering on outputs that went idle.
    pub fn wake_udev(&mut self) {
        let Some(u) = self.udev() else { return };
        let mut todo = vec![];
        for (node, d) in u.devices.iter_mut() {
            for (crtc, s) in d.surfaces.iter_mut() {
                if s.idle {
                    s.idle = false;
                    todo.push((*node, *crtc));
                }
            }
        }
        for (node, crtc) in todo {
            self.loop_handle.insert_idle(move |state| state.render_surface(node, crtc));
        }
    }

    pub fn render_surface(&mut self, node: DrmNode, crtc: crtc::Handle) {
        let Backend::Udev(mut u) = std::mem::replace(&mut self.backend, Backend::None) else {
            return;
        };
        if !u.session.is_active() {
            self.backend = Backend::Udev(u);
            return;
        }
        let mut queued = false;
        let mut output = None;
        if let (Some(dev), Some(renderer)) = (u.devices.get_mut(&node), u.renderer.as_mut()) {
            if let Some(s) = dev.surfaces.get_mut(&crtc) {
                output = Some(s.output.clone());
                let elements = self.scene(renderer, &s.output);
                if self.output().as_ref() == Some(&s.output) {
                    let size = s.output.current_mode().map(|m| m.size).unwrap_or_default();
                    self.take_pending_screenshot(renderer, &elements, size);
                }
                let elements = self.postprocess(renderer, elements, &s.output);
                // flush the blur targets' deferred cleanup before DRM binds its own buffer
                let _ = smithay::backend::renderer::Renderer::cleanup_texture_cache(renderer);
                let mut damaged = false;
                match s.drm.render_frame(
                    renderer,
                    &elements,
                    [0.05, 0.05, 0.08, 1.0],
                    FrameFlags::DEFAULT,
                ) {
                    Ok(res) if !res.is_empty => {
                        damaged = true;
                        match s.drm.queue_frame(()) {
                            Ok(()) => queued = true,
                            Err(err) => warn!("queue_frame: {err}"),
                        }
                    }
                    Ok(_) => {}
                    Err(err) => warn!("render_frame: {err}"),
                }
                let out = s.output.clone();
                self.fulfil_screencopy(renderer, &elements, &out, damaged);
            }
        }
        self.backend = Backend::Udev(u);
        if let Some(o) = output {
            self.post_render(&o);
            if !queued {
                if self.needs_render(&o) {
                    // an animation without damage yet: try again next frame
                    self.schedule_retry(node, crtc);
                } else if let Some(s) = self.udev().and_then(|u| u.devices.get_mut(&node)).and_then(|d| d.surfaces.get_mut(&crtc)) {
                    s.idle = true;
                }
            }
        }
    }
}
