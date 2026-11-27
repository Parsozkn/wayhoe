//! Super+Tab app switcher.
use super::{
    draw::{blit, fill_rrect, Weight},
    hash_of, GlassCtx, Layer, Resources, Theme,
};
use crate::render::WayhoeElement;
use smithay::{backend::renderer::gles::GlesRenderer, utils::Rectangle};

const ICON: f32 = 96.0;
const CELL: f32 = 118.0;
const PAD: f32 = 16.0;

pub struct Switcher {
    /// app ids, most recent first
    pub apps: Vec<String>,
    pub selected: usize,
    layer: Layer,
}

impl Switcher {
    pub fn new(apps: Vec<String>) -> Self {
        let selected = if apps.len() > 1 { 1 } else { 0 };
        Switcher {
            apps,
            selected,
            layer: Layer::default(),
        }
    }

    pub fn step(&mut self, back: bool) {
        let n = self.apps.len().max(1);
        self.selected = if back {
            (self.selected + n - 1) % n
        } else {
            (self.selected + 1) % n
        };
    }

    pub fn current(&self) -> Option<&String> {
        self.apps.get(self.selected)
    }

    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        out_size: (i32, i32),
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        let n = self.apps.len() as f32;
        let w = (n * CELL + PAD * 2.0) as i32;
        let h = (CELL + PAD * 2.0 + 26.0) as i32;
        let rect = Rectangle::new(
            ((out_size.0 - w) / 2, (out_size.1 - h) / 2).into(),
            (w, h).into(),
        );
        let apps = self.apps.clone();
        let sel = self.selected;
        self.layer
            .update(hash_of((theme.dark, &apps, sel)), rect, |p| {
                for (i, id) in apps.iter().enumerate() {
                    let x = PAD + i as f32 * CELL;
                    if i == sel {
                        fill_rrect(p, x, PAD, CELL, CELL, 18.0, theme.tile().alpha(1.6));
                    }
                    if let Some(pix) = res.icon(id, ICON as u32) {
                        blit(
                            p,
                            &pix,
                            x + (CELL - ICON) / 2.0,
                            PAD + (CELL - ICON) / 2.0,
                            ICON,
                            ICON,
                            1.0,
                        );
                    }
                }
                if let Some(id) = apps.get(sel) {
                    let name = res.app_name(id);
                    let tw = res.fonts.width(&name, 13.0, Weight::Medium);
                    let cx = PAD + sel as f32 * CELL + CELL / 2.0;
                    let x = (cx - tw / 2.0).clamp(8.0, w as f32 - tw - 8.0);
                    res.fonts.draw(
                        p,
                        &name,
                        x,
                        PAD + CELL + 19.0,
                        13.0,
                        Weight::Medium,
                        theme.label(),
                    );
                }
            });
        if let Some(e) = self.layer.element(r, 1.0) {
            out.push(e);
        }
        out.push(glass.panel(rect, &theme.panel_glass(28.0)));
        out.push(glass.shadow(rect, 28.0, 1.0));
    }
}
