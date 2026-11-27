//! Live backdrop blur: everything below the shell is rendered offscreen each
//! frame and blurred with the dual Kawase filter (down to 1/8, back up to 1/4).
//! Glass panels then sample this instead of a static wallpaper blur.
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::texture::TextureBuffer,
            gles::{GlesError, GlesRenderer, GlesTexProgram, GlesTexture, Uniform},
            Bind, Frame, Offscreen, Renderer,
        },
    },
    utils::{Buffer, Physical, Rectangle, Size, Transform},
};

use crate::render::WayhoeElement;

const DOWN: &str = r#"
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
uniform vec2 halfpixel;
void main() {
    vec4 sum = texture2D(tex, v_coords) * 4.0;
    sum += texture2D(tex, v_coords - halfpixel);
    sum += texture2D(tex, v_coords + halfpixel);
    sum += texture2D(tex, v_coords + vec2(halfpixel.x, -halfpixel.y));
    sum += texture2D(tex, v_coords - vec2(halfpixel.x, -halfpixel.y));
    gl_FragColor = sum / 8.0 * alpha;
}
"#;

const UP: &str = r#"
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
uniform vec2 halfpixel;
void main() {
    vec4 sum = texture2D(tex, v_coords + vec2(-halfpixel.x * 2.0, 0.0));
    sum += texture2D(tex, v_coords + vec2(-halfpixel.x, halfpixel.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(0.0, halfpixel.y * 2.0));
    sum += texture2D(tex, v_coords + vec2(halfpixel.x, halfpixel.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(halfpixel.x * 2.0, 0.0));
    sum += texture2D(tex, v_coords + vec2(halfpixel.x, -halfpixel.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(0.0, -halfpixel.y * 2.0));
    sum += texture2D(tex, v_coords + vec2(-halfpixel.x, -halfpixel.y)) * 2.0;
    gl_FragColor = sum / 12.0 * alpha;
}
"#;

pub struct Backdrop {
    size: Size<i32, Physical>,
    full: GlesTexture,
    /// 1/2, 1/4, 1/8
    down: Vec<(GlesTexture, Size<i32, Physical>)>,
    /// result at 1/4
    up: GlesTexture,
    damage: OutputDamageTracker,
    down_prog: GlesTexProgram,
    up_prog: GlesTexProgram,
    primed: bool,
}

fn tex(r: &mut GlesRenderer, s: Size<i32, Physical>) -> Result<GlesTexture, GlesError> {
    r.create_buffer(
        Fourcc::Abgr8888,
        Size::<i32, Buffer>::from((s.w.max(1), s.h.max(1))),
    )
}

impl Backdrop {
    pub fn new(r: &mut GlesRenderer, size: Size<i32, Physical>, scale: f64) -> Result<Self, GlesError> {
        crate::memlog("backdrop create");
        let down = [2, 4, 8]
            .iter()
            .map(|d| {
                let s = Size::from((size.w / d, size.h / d));
                tex(r, s).map(|t| (t, s))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Backdrop {
            size,
            full: tex(r, size)?,
            up: tex(r, down[1].1)?,
            down,
            damage: OutputDamageTracker::new(size, scale, Transform::Normal),
            down_prog: r.compile_custom_texture_shader(
                DOWN,
                &[smithay::backend::renderer::gles::UniformName::new(
                    "halfpixel",
                    smithay::backend::renderer::gles::UniformType::_2f,
                )],
            )?,
            up_prog: r.compile_custom_texture_shader(
                UP,
                &[smithay::backend::renderer::gles::UniformName::new(
                    "halfpixel",
                    smithay::backend::renderer::gles::UniformType::_2f,
                )],
            )?,
            primed: false,
        })
    }

    pub fn size(&self) -> Size<i32, Physical> {
        self.size
    }

    fn pass(
        r: &mut GlesRenderer,
        src: &GlesTexture,
        src_size: Size<i32, Physical>,
        dst: &mut GlesTexture,
        dst_size: Size<i32, Physical>,
        prog: &GlesTexProgram,
        spread: f32,
    ) -> Result<(), GlesError> {
        let mut fb = r.bind(dst)?;
        let mut frame = r.render(&mut fb, dst_size, Transform::Normal)?;
        let dst_rect = Rectangle::from_size(dst_size);
        let half = [
            spread * 0.5 / src_size.w as f32,
            spread * 0.5 / src_size.h as f32,
        ];
        frame.render_texture_from_to(
            src,
            Rectangle::from_size(Size::<f64, Buffer>::from((
                src_size.w as f64,
                src_size.h as f64,
            ))),
            dst_rect,
            &[dst_rect],
            &[],
            Transform::Normal,
            1.0,
            Some(prog),
            &[Uniform::new("halfpixel", half)],
        )?;
        let _ = frame.finish()?;
        Ok(())
    }

    /// Renders `below` and returns a blurred copy at 1/4 resolution.
    pub fn capture(
        &mut self,
        r: &mut GlesRenderer,
        below: &[WayhoeElement],
    ) -> Result<TextureBuffer<GlesTexture>, Box<dyn std::error::Error>> {
        let changed = {
            let mut fb = r.bind(&mut self.full)?;
            // the texture keeps last frame's content: age 1 redraws only what changed
            let age = if self.primed { 1 } else { 0 };
            let res = self.damage.render_output(r, &mut fb, age, below, [0.0, 0.0, 0.0, 1.0])?;
            res.damage.map(|d| !d.is_empty()).unwrap_or(false)
        };
        if self.primed && !changed {
            return Ok(TextureBuffer::from_texture(r, self.up.clone(), 1, Transform::Normal, None));
        }
        self.primed = true;
        let spread = 1.6;
        let (t0, s0) = (&mut self.down[0].0.clone(), self.down[0].1);
        Self::pass(r, &self.full, self.size, t0, s0, &self.down_prog, spread)?;
        for i in 1..self.down.len() {
            let (src, ss) = (self.down[i - 1].0.clone(), self.down[i - 1].1);
            let (mut dst, ds) = (self.down[i].0.clone(), self.down[i].1);
            Self::pass(r, &src, ss, &mut dst, ds, &self.down_prog, spread)?;
        }
        let (src, ss) = (self.down[2].0.clone(), self.down[2].1);
        let ds = self.down[1].1;
        Self::pass(r, &src, ss, &mut self.up, ds, &self.up_prog, spread)?;
        Ok(TextureBuffer::from_texture(
            r,
            self.up.clone(),
            1,
            Transform::Normal,
            None,
        ))
    }
}
