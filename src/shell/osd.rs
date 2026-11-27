//! Volume / brightness HUD: a small glass pill under the menu bar.
use super::{
    draw::{fill_rrect, Rgba, Weight},
    hash_of, GlassCtx, Layer, Resources, Theme, MENUBAR_H,
};
use crate::render::WayhoeElement;
use smithay::{backend::renderer::gles::GlesRenderer, utils::Rectangle};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Volume,
    Brightness,
}

pub struct Osd {
    pub kind: Kind,
    pub value: f32,
    pub muted: bool,
    shown: Instant,
    layer: Layer,
}

const W: i32 = 300;
const H: i32 = 58;
const SHOW: f32 = 1.6;

impl Osd {
    pub fn new(kind: Kind, value: f32, muted: bool) -> Self {
        Osd {
            kind,
            value: value.clamp(0.0, 1.0),
            muted,
            shown: Instant::now(),
            layer: Layer::default(),
        }
    }

    pub fn update(&mut self, kind: Kind, value: f32, muted: bool) {
        self.kind = kind;
        self.value = value.clamp(0.0, 1.0);
        self.muted = muted;
        self.shown = Instant::now();
    }

    pub fn alive(&self) -> bool {
        self.shown.elapsed().as_secs_f32() < SHOW
    }

    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        width: i32,
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        let t = self.shown.elapsed().as_secs_f32();
        let alpha = super::ease_out((t / 0.15).min(1.0))
            * (1.0 - ((t - (SHOW - 0.3)) / 0.3).clamp(0.0, 1.0));
        let rect = Rectangle::new((width - W - 10, MENUBAR_H + 8).into(), (W, H).into());
        let (kind, v, muted) = (self.kind, self.value, self.muted);
        self.layer.update(
            hash_of((theme.dark, kind, (v * 100.0) as i32, muted)),
            rect,
            |p| {
                let f = &res.fonts;
                let label = match kind {
                    Kind::Volume => "Sound",
                    Kind::Brightness => "Display",
                };
                f.draw(p, label, 16.0, 22.0, 13.0, Weight::Semibold, theme.label());
                let (sx, sy, sw, sh) = (16.0, 30.0, W as f32 - 32.0, 16.0);
                let track = if theme.dark {
                    Rgba::hex(0xffffff, 0.16)
                } else {
                    Rgba::hex(0x000000, 0.10)
                };
                fill_rrect(p, sx, sy, sw, sh, sh / 2.0, track);
                let shown = if muted { 0.0 } else { v };
                fill_rrect(
                    p,
                    sx,
                    sy,
                    (sw * shown).max(sh),
                    sh,
                    sh / 2.0,
                    Rgba::hex(0xffffff, 0.95),
                );
                let pct = if muted {
                    "Muted".to_string()
                } else {
                    format!("{}%", (v * 100.0).round() as i32)
                };
                let pw = f.width(&pct, 12.0, Weight::Medium);
                f.draw(
                    p,
                    &pct,
                    W as f32 - 16.0 - pw,
                    22.0,
                    12.0,
                    Weight::Medium,
                    theme.secondary(),
                );
            },
        );
        if let Some(e) = self.layer.element(r, alpha) {
            out.push(e);
        }
        let mut style = theme.panel_glass(H as f32 / 2.0);
        style.alpha = alpha;
        out.push(glass.panel(rect, &style));
        out.push(glass.shadow(rect, H as f32 / 2.0, alpha));
    }
}
