//! Nested backend: Wayhoe runs as a window inside another compositor.
use std::time::Duration;

use smithay::{
    backend::{
        renderer::{
            damage::OutputDamageTracker, gles::GlesRenderer, ImportDma, ImportEgl, ImportMemWl,
        },
        winit::{self, WinitEvent, WinitGraphicsBackend},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::{
        timer::{TimeoutAction, Timer},
        LoopHandle,
    },
    utils::Transform,
    wayland::dmabuf::DmabufFeedbackBuilder,
};

use crate::{backend::Backend, Wayhoe};

pub struct WinitData {
    pub backend: WinitGraphicsBackend<GlesRenderer>,
    damage_tracker: OutputDamageTracker,
    output: Output,
    frames: u64,
}

pub fn init(
    handle: &LoopHandle<'static, Wayhoe>,
    state: &mut Wayhoe,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mut backend, winit) = winit::init::<GlesRenderer>()?;
    backend.window().set_title("Wayhoe");
    // we draw our own cursor
    backend.window().set_cursor_visible(false);

    let mode = Mode {
        size: backend.window_size(),
        refresh: 60_000,
    };
    let output = Output::new(
        "winit".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Wayhoe".into(),
            model: "Nested".into(),
        },
    );
    let _global = output.create_global::<Wayhoe>(&state.display_handle);
    let scale = smithay::output::Scale::Fractional(state.config.output_scale("winit"));
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        Some(scale),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));

    if backend
        .renderer()
        .bind_wl_display(&state.display_handle)
        .is_ok()
    {
        tracing::info!("EGL hardware acceleration enabled");
    }
    let formats = backend.renderer().dmabuf_formats();
    if let Some(node) = smithay::backend::egl::EGLDevice::device_for_display(
        backend.renderer().egl_context().display(),
    )
    .ok()
    .and_then(|d| d.try_get_render_node().ok().flatten())
    {
        if let Ok(feedback) = DmabufFeedbackBuilder::new(node.dev_id(), formats.clone()).build() {
            state.dmabuf_global = Some(
                state
                    .dmabuf_state
                    .create_global_with_default_feedback::<Wayhoe>(
                        &state.display_handle,
                        &feedback,
                    ),
            );
        }
    }
    if state.dmabuf_global.is_none() {
        state.dmabuf_global = Some(
            state
                .dmabuf_state
                .create_global::<Wayhoe>(&state.display_handle, formats),
        );
    }
    state
        .shm_state
        .update_formats(backend.renderer().shm_formats());

    let damage_tracker = OutputDamageTracker::from_output(&output);
    state.backend = Backend::Winit(WinitData {
        backend,
        damage_tracker,
        output: output.clone(),
        frames: 0,
    });

    handle.insert_source(winit, move |event, _, state| match event {
        WinitEvent::Resized { size, .. } => {
            state.wake();
            output.change_current_state(
                Some(Mode {
                    size,
                    refresh: 60_000,
                }),
                None,
                None,
                None,
            );
            state.on_output_resized();
        }
        WinitEvent::Input(event) => state.process_input_event(event),
        WinitEvent::Redraw => render(state),
        WinitEvent::CloseRequested => state.loop_signal.stop(),
        _ => (),
    })?;

    // drive ~60 fps; winit redraw requests alone stall when the window is hidden
    handle.insert_source(Timer::immediate(), |_, _, state| {
        if let Backend::Winit(w) = &state.backend {
            if state.needs_render(&w.output) {
                w.backend.window().request_redraw();
            }
        }
        TimeoutAction::ToDuration(Duration::from_millis(16))
    })?;
    Ok(())
}

fn render(state: &mut Wayhoe) {
    let Backend::Winit(mut w) = std::mem::replace(&mut state.backend, Backend::None) else {
        return;
    };
    let output = w.output.clone();
    let res = (|| -> Result<(), Box<dyn std::error::Error>> {
        // build the scene first: the live blur binds its own offscreen targets
        let elements = state.scene(w.backend.renderer(), &output);
        let size = output.current_mode().map(|m| m.size).unwrap_or_default();
        state.take_pending_screenshot(w.backend.renderer(), &elements, size);
        let elements = state.postprocess(w.backend.renderer(), elements, &output);
        // flush the offscreen blur targets' deferred cleanup before switching to the window surface
        smithay::backend::renderer::Renderer::cleanup_texture_cache(w.backend.renderer())?;
        let (renderer, mut fb) = w.backend.bind()?;
        let result = w.damage_tracker.render_output(
            renderer,
            &mut fb,
            0,
            &elements,
            [0.05, 0.05, 0.08, 1.0],
        )?;
        w.frames += 1;
        if let Ok(path) = std::env::var("WAYHOE_SCREENSHOT") {
            // debug aid: dump one frame once things settled
            let at: u64 = std::env::var("WAYHOE_SCREENSHOT_FRAME")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(90);
            if w.frames == at {
                screenshot(
                    renderer,
                    &fb,
                    output.current_mode().map(|m| m.size).unwrap_or_default(),
                    &path,
                );
            }
        }
        let damaged = result.damage.map(|d| !d.is_empty()).unwrap_or(false);
        drop(fb);
        w.backend.submit(result.damage.map(|d| d.as_slice()))?;
        state.fulfil_screencopy(w.backend.renderer(), &elements, &output, damaged);
        Ok(())
    })();
    if let Err(err) = res {
        tracing::warn!("render failed: {err}");
    }
    state.backend = Backend::Winit(w);
    state.post_render(&output);
}

fn screenshot(
    r: &mut GlesRenderer,
    fb: &smithay::backend::renderer::gles::GlesTarget<'_>,
    size: smithay::utils::Size<i32, smithay::utils::Physical>,
    path: &str,
) {
    use smithay::backend::{allocator::Fourcc, renderer::ExportMem};
    let region = smithay::utils::Rectangle::from_size((size.w, size.h).into());
    let res = r
        .copy_framebuffer(fb, region, Fourcc::Abgr8888)
        .and_then(|m| r.map_texture(&m).map(|d| d.to_vec()));
    match res {
        Ok(data) => {
            // GL framebuffers are bottom-up
            let row = size.w as usize * 4;
            let flipped: Vec<u8> = data.chunks(row).rev().flatten().copied().collect();
            match image::save_buffer(
                path,
                &flipped,
                size.w as u32,
                size.h as u32,
                image::ColorType::Rgba8,
            ) {
                Ok(()) => tracing::info!("screenshot saved to {path}"),
                Err(e) => tracing::warn!("screenshot: {e}"),
            }
        }
        Err(e) => tracing::warn!("screenshot: {e:?}"),
    }
}
