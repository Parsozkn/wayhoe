//! Render elements and GLSL shaders (shadows, rounded clipping, Liquid Glass).
use smithay::{
    backend::renderer::{
        element::{
            memory::MemoryRenderBufferRenderElement,
            surface::WaylandSurfaceRenderElement,
            texture::{TextureBuffer, TextureRenderElement},
            Element, Id, Kind, RenderElement, UnderlyingStorage,
        },
        gles::{
            element::{PixelShaderElement, TextureShaderElement},
            GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture,
            Uniform, UniformName, UniformType,
        },
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    render_elements,
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};

thread_local! {
    /// scale of the output currently being drawn
    static RENDER_SCALE: std::cell::Cell<f64> = const { std::cell::Cell::new(1.0) };
}

pub fn render_scale() -> f64 {
    RENDER_SCALE.with(|c| c.get())
}

pub fn set_render_scale(s: f64) {
    RENDER_SCALE.with(|c| c.set(s.max(0.25)));
}

render_elements! {
    /// What Mission Control scales: client surfaces and title bars.
    pub InnerElement<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
    Clipped=ClippedSurface,
    Pixel=PixelShaderElement,
    Texture=TextureRenderElement<GlesTexture>,
}

render_elements! {
    pub WayhoeElement<=GlesRenderer>;
    Scaled=smithay::backend::renderer::element::utils::RelocateRenderElement<smithay::backend::renderer::element::utils::RescaleRenderElement<InnerElement>>,
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Clipped=ClippedSurface,
    Pixel=PixelShaderElement,
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
    Glass=TextureShaderElement,
    Texture=TextureRenderElement<GlesTexture>,
}

const SDF: &str = r#"
float rbox(vec2 p, vec2 c, vec2 hs, float r) {
    vec2 q = abs(p - c) - hs + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
"#;

const SHADOW: &str = r#"
precision mediump float;
uniform float alpha;
uniform vec2 size;
varying vec2 v_coords;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
uniform vec4 rect;   // shadow caster (x, y, w, h) in element px
uniform vec4 cut;    // window rect, shadow is not drawn under it
uniform float radius;
uniform float blur;
uniform vec4 color;  // premultiplied
//SDF
void main() {
    vec2 p = v_coords * size;
    float d = rbox(p, rect.xy + rect.zw * 0.5, rect.zw * 0.5, radius);
    float a = 1.0 - smoothstep(-blur * 0.5, blur, d);
    a = a * a;
    float dc = rbox(p, cut.xy + cut.zw * 0.5, cut.zw * 0.5, radius);
    a *= smoothstep(-1.0, 0.5, dc);
    gl_FragColor = color * a * alpha;
}
"#;

const RRECT: &str = r#"
precision mediump float;
uniform float alpha;
uniform vec2 size;
varying vec2 v_coords;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
uniform float radius;
uniform float border;
uniform vec4 fill;    // premultiplied
uniform vec4 stroke;  // premultiplied
//SDF
void main() {
    vec2 p = v_coords * size;
    float d = rbox(p, size * 0.5, size * 0.5, radius);
    float inside = 1.0 - smoothstep(-0.5, 0.5, d);
    float edge = border > 0.0 ? inside * smoothstep(-border - 0.5, -border + 0.5, d) : 0.0;
    gl_FragColor = (fill * (inside - edge) + stroke * edge) * alpha;
}
"#;

const CLIP: &str = r#"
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
uniform vec4 win;      // clip rect in output px
uniform vec4 dst;      // this element's rect in output px
uniform vec4 radii;    // tl, tr, br, bl
void main() {
    vec4 color = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif
    vec2 p = dst.xy + v_coords * dst.zw - win.xy;
    vec2 s = win.zw;
    float r = p.x < s.x * 0.5 ? (p.y < s.y * 0.5 ? radii.x : radii.w) : (p.y < s.y * 0.5 ? radii.y : radii.z);
    vec2 q = abs(p - s * 0.5) - s * 0.5 + r;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
    float mask = 1.0 - smoothstep(-0.5, 0.5, d);
    gl_FragColor = color * alpha * mask;
}
"#;

const GLASS: &str = r#"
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
uniform vec4 src;     // sampled region in normalized texture coords
uniform vec2 psize;   // panel size in px
uniform float radius;
uniform vec4 tint_color;  // straight rgb + mix amount
uniform float rim;        // edge highlight strength
uniform float refract;    // edge refraction in px
//SDF
void main() {
    vec2 t = (v_coords - src.xy) / src.zw;
    vec2 p = t * psize;
    float d = rbox(p, psize * 0.5, psize * 0.5, radius);
    // outward normal of the rounded box
    vec2 c = clamp(p, vec2(radius), psize - radius);
    vec2 n = p - c;
    if (length(n) < 0.001) {
        vec2 e = min(p, psize - p);
        n = e.x < e.y ? vec2(p.x < psize.x * 0.5 ? -1.0 : 1.0, 0.0) : vec2(0.0, p.y < psize.y * 0.5 ? -1.0 : 1.0);
    }
    n = normalize(n);
    // lens: pixels near the rim sample from further inside
    float bend = 1.0 - smoothstep(0.0, 22.0, -d);
    vec2 off = -n * bend * bend * refract / psize * src.zw;
    vec3 col = texture2D(tex, v_coords + off).rgb;
    float l = dot(col, vec3(0.2126, 0.7152, 0.0722));
    col = mix(vec3(l), col, 1.35);                   // vibrancy
    col = mix(col, tint_color.rgb, tint_color.a);
    // specular rim, brightest where the light (top-left) hits
    float edge = 1.0 - smoothstep(0.0, 1.6, -d);
    float lit = 0.35 + 0.65 * abs(dot(n, normalize(vec2(-0.6, -1.0))));
    col += vec3(edge * lit * rim);
    // soft inner glow along the top
    col += vec3((1.0 - smoothstep(0.0, 10.0, -d)) * 0.06 * rim * step(0.0, psize.y * 0.5 - p.y));
    float mask = 1.0 - smoothstep(-0.5, 0.5, d);
    gl_FragColor = vec4(clamp(col, 0.0, 1.0), 1.0) * mask * alpha;
}
"#;

pub struct Shaders {
    pub shadow: GlesPixelProgram,
    pub rrect: GlesPixelProgram,
    pub clip: GlesTexProgram,
    pub glass: GlesTexProgram,
}

impl Shaders {
    pub fn compile(r: &mut GlesRenderer) -> Result<Self, GlesError> {
        use UniformType::*;
        let u = |n: &'static str, t| UniformName::new(n, t);
        Ok(Shaders {
            shadow: r.compile_custom_pixel_shader(
                SHADOW.replace("//SDF", SDF),
                &[
                    u("rect", _4f),
                    u("cut", _4f),
                    u("radius", _1f),
                    u("blur", _1f),
                    u("color", _4f),
                ],
            )?,
            rrect: r.compile_custom_pixel_shader(
                RRECT.replace("//SDF", SDF),
                &[
                    u("radius", _1f),
                    u("border", _1f),
                    u("fill", _4f),
                    u("stroke", _4f),
                ],
            )?,
            clip: r.compile_custom_texture_shader(
                CLIP,
                &[u("win", _4f), u("dst", _4f), u("radii", _4f)],
            )?,
            glass: r.compile_custom_texture_shader(
                GLASS.replace("//SDF", SDF),
                &[
                    u("src", _4f),
                    u("psize", _2f),
                    u("radius", _1f),
                    u("tint_color", _4f),
                    u("rim", _1f),
                    u("refract", _1f),
                ],
            )?,
        })
    }

    /// Soft drop shadow around `win` (logical, output-relative).
    pub fn shadow(
        &self,
        win: Rectangle<i32, Logical>,
        radius: f32,
        blur: f32,
        dy: f32,
        color: [f32; 4],
    ) -> PixelShaderElement {
        let pad = (blur * 2.0 + dy.abs()) as i32;
        let area = Rectangle::new(
            win.loc - Point::from((pad, pad)),
            win.size + Size::from((pad * 2, pad * 2)),
        );
        PixelShaderElement::new(
            self.shadow.clone(),
            area,
            None,
            1.0,
            vec![
                Uniform::new(
                    "rect",
                    [
                        pad as f32,
                        pad as f32 + dy,
                        win.size.w as f32,
                        win.size.h as f32,
                    ],
                ),
                Uniform::new(
                    "cut",
                    [pad as f32, pad as f32, win.size.w as f32, win.size.h as f32],
                ),
                Uniform::new("radius", radius),
                Uniform::new("blur", blur),
                Uniform::new("color", color),
            ],
            Kind::Unspecified,
        )
    }

    pub fn rrect(
        &self,
        area: Rectangle<i32, Logical>,
        radius: f32,
        border: f32,
        fill: [f32; 4],
        stroke: [f32; 4],
    ) -> PixelShaderElement {
        PixelShaderElement::new(
            self.rrect.clone(),
            area,
            None,
            1.0,
            vec![
                Uniform::new("radius", radius),
                Uniform::new("border", border),
                Uniform::new("fill", premul(fill)),
                Uniform::new("stroke", premul(stroke)),
            ],
            Kind::Unspecified,
        )
    }

    /// Liquid Glass panel sampling the blurred wallpaper.
    pub fn glass(
        &self,
        blur: &TextureBuffer<GlesTexture>,
        blur_div: f64,
        tex_size: (u32, u32),
        area: Rectangle<i32, Logical>,
        style: &GlassStyle,
    ) -> TextureShaderElement {
        let src = Rectangle::new(
            Point::from((area.loc.x as f64 / blur_div, area.loc.y as f64 / blur_div)),
            Size::from((area.size.w as f64 / blur_div, area.size.h as f64 / blur_div)),
        );
        let inner = TextureRenderElement::from_texture_buffer(
            area.loc.to_f64().to_physical(render_scale()),
            blur,
            Some(style.alpha),
            Some(src),
            Some(area.size),
            Kind::Unspecified,
        );
        let (tw, th) = (tex_size.0 as f32, tex_size.1 as f32);
        TextureShaderElement::new(
            inner,
            self.glass.clone(),
            vec![
                Uniform::new(
                    "src",
                    [
                        src.loc.x as f32 / tw,
                        src.loc.y as f32 / th,
                        src.size.w as f32 / tw,
                        src.size.h as f32 / th,
                    ],
                ),
                Uniform::new("psize", [area.size.w as f32, area.size.h as f32]),
                Uniform::new("radius", style.radius),
                Uniform::new("tint_color", style.tint),
                Uniform::new("rim", style.rim),
                Uniform::new("refract", style.refract),
            ],
        )
    }
}

#[derive(Clone, Copy)]
pub struct GlassStyle {
    pub radius: f32,
    /// rgb + mix factor
    pub tint: [f32; 4],
    pub rim: f32,
    pub refract: f32,
    pub alpha: f32,
}

pub fn premul(c: [f32; 4]) -> [f32; 4] {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

/// A client surface drawn with rounded corners.
pub struct ClippedSurface {
    pub inner: WaylandSurfaceRenderElement<GlesRenderer>,
    pub program: GlesTexProgram,
    /// clip rect, output-relative physical px
    pub clip: Rectangle<i32, Physical>,
    pub radii: [f32; 4],
    /// the inner element's own (unanimated) rect: the clip follows it when
    /// the element is drawn scaled
    pub geo: Rectangle<i32, Physical>,
}

impl ClippedSurface {
    pub fn new(inner: WaylandSurfaceRenderElement<GlesRenderer>, program: GlesTexProgram, clip: Rectangle<i32, Physical>, radii: [f32; 4], scale: f64) -> Self {
        let geo = inner.geometry(Scale::from(scale));
        ClippedSurface { inner, program, clip, radii, geo }
    }
}

/// Unscaled shell/window element into the scene type.
pub fn outer(e: InnerElement) -> WayhoeElement {
    match e {
        InnerElement::Surface(e) => e.into(),
        InnerElement::Memory(e) => e.into(),
        InnerElement::Clipped(e) => e.into(),
        InnerElement::Pixel(e) => e.into(),
        InnerElement::Texture(e) => e.into(),
        #[allow(unreachable_patterns)]
        _ => unreachable!(),
    }
}

impl Element for ClippedSurface {
    fn id(&self) -> &Id {
        self.inner.id()
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        self.inner.src()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }
    fn transform(&self) -> Transform {
        self.inner.transform()
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }
    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // corners are transparent now
        OpaqueRegions::default()
    }
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl RenderElement<GlesRenderer> for ClippedSurface {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let r = |v: Rectangle<i32, Physical>| {
            [
                v.loc.x as f32,
                v.loc.y as f32,
                v.size.w as f32,
                v.size.h as f32,
            ]
        };
        // map the clip rect into wherever (and however scaled) we're drawn
        let sx = dst.size.w as f64 / self.geo.size.w.max(1) as f64;
        let sy = dst.size.h as f64 / self.geo.size.h.max(1) as f64;
        let clip = Rectangle::<i32, Physical>::new(
            (dst.loc.x + ((self.clip.loc.x - self.geo.loc.x) as f64 * sx) as i32, dst.loc.y + ((self.clip.loc.y - self.geo.loc.y) as f64 * sy) as i32).into(),
            ((self.clip.size.w as f64 * sx) as i32, (self.clip.size.h as f64 * sy) as i32).into(),
        );
        let radii = self.radii.map(|r| r * sx as f32);
        frame.override_default_tex_program(
            self.program.clone(),
            vec![
                Uniform::new("win", r(clip)),
                Uniform::new("dst", r(dst)),
                Uniform::new("radii", radii),
            ],
        );
        let res = self.inner.draw(frame, src, dst, damage, &[]);
        frame.clear_tex_program_override();
        res
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        // never scan out directly, the shader must run
        None
    }
}
