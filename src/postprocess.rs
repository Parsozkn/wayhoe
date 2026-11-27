//! Accessibility post-processing: screen zoom that follows the pointer and
//! inverted colors. The scene is drawn offscreen once, then shown through one
//! textured quad. Costs nothing while both are off.
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::{texture::TextureRenderElement, Id, Kind},
            gles::{element::TextureShaderElement, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType},
            Bind, Offscreen, Renderer,
        },
    },
    output::Output,
    utils::{Buffer, Physical, Rectangle, Size, Transform},
};

use crate::{render::WayhoeElement, Wayhoe};

const SHADER: &str = r#"
#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
uniform float invert;
void main() {
    vec4 c = texture2D(tex, v_coords);
    if (invert > 0.5) {
        c.rgb = c.a - c.rgb;
    }
    gl_FragColor = c * alpha;
}
"#;

#[derive(Default)]
pub struct Post {
    target: Option<(Size<i32, Physical>, GlesTexture, OutputDamageTracker)>,
    program: Option<GlesTexProgram>,
}

impl Wayhoe {
    pub fn post_active(&self) -> bool {
        self.zoom > 1.001 || self.invert
    }

    pub fn postprocess(&mut self, r: &mut GlesRenderer, elements: Vec<WayhoeElement>, output: &Output) -> Vec<WayhoeElement> {
        if !self.post_active() {
            self.post.target = None;
            return elements;
        }
        match self.post_inner(r, &elements, output) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("zoom/invert failed: {e}");
                elements
            }
        }
    }

    fn post_inner(&mut self, r: &mut GlesRenderer, elements: &[WayhoeElement], output: &Output) -> Result<Vec<WayhoeElement>, Box<dyn std::error::Error>> {
        let size = output.current_mode().map(|m| m.size).unwrap_or_default();
        let scale = output.current_scale().fractional_scale();
        if self.post.program.is_none() {
            self.post.program = Some(r.compile_custom_texture_shader(SHADER, &[UniformName::new("invert", UniformType::_1f)])?);
        }
        if self.post.target.as_ref().map(|t| t.0 != size).unwrap_or(true) {
            let tex: GlesTexture = r.create_buffer(Fourcc::Abgr8888, Size::<i32, Buffer>::from((size.w, size.h)))?;
            self.post.target = Some((size, tex, OutputDamageTracker::new(size, scale, Transform::Normal)));
        }
        let (_, tex, damage) = self.post.target.as_mut().unwrap();
        {
            let mut tex2 = tex.clone();
            let mut fb = r.bind(&mut tex2)?;
            damage.render_output(r, &mut fb, 0, elements, [0.0, 0.0, 0.0, 1.0])?;
        }
        // the zoomed window follows the pointer (in texture pixels)
        let geo = self.space.output_geometry(output).unwrap_or_default();
        let p = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default() - geo.loc.to_f64();
        let (w, h) = (size.w as f64 / self.zoom, size.h as f64 / self.zoom);
        let cx = (p.x * scale).clamp(w / 2.0, size.w as f64 - w / 2.0);
        let cy = (p.y * scale).clamp(h / 2.0, size.h as f64 - h / 2.0);
        let src = Rectangle::new((cx - w / 2.0, cy - h / 2.0).into(), (w, h).into());
        let logical = geo.size;
        let el = TextureRenderElement::from_static_texture(Id::new(), r.context_id(), (0.0, 0.0), tex.clone(), 1, Transform::Normal, None, Some(src), Some(logical), None, Kind::Unspecified);
        let shaded = TextureShaderElement::new(el, self.post.program.clone().unwrap(), vec![Uniform::new("invert", if self.invert { 1.0f32 } else { 0.0 })]);
        let _ = Rectangle::<i32, Physical>::default();
        Ok(vec![shaded.into()])
    }
}
