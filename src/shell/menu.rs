//! Glass drop-down menus (menu bar menus).
use super::{
    contains,
    draw::{fill_rrect, line, Rgba, Weight},
    hash_of, Action, GlassCtx, Layer, Resources, Theme,
};
use crate::render::WayhoeElement;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    utils::{Logical, Point, Rectangle},
};

#[derive(Clone, Debug)]
pub enum Item {
    Entry {
        label: String,
        shortcut: String,
        action: Option<Action>,
    },
    Sep,
}

pub fn entry(label: &str, shortcut: &str, action: Option<Action>) -> Item {
    Item::Entry {
        label: label.into(),
        shortcut: shortcut.into(),
        action,
    }
}

const ROW_H: i32 = 22;
const SEP_H: i32 = 11;
const PAD: i32 = 5;
const RADIUS: f32 = 12.0;

pub struct DropMenu {
    pub owner: usize,
    pub items: Vec<Item>,
    pub rect: Rectangle<i32, Logical>,
    pub hover: Option<usize>,
    layer: Layer,
    pub opened: std::time::Instant,
}

impl DropMenu {
    pub fn new(res: &Resources, owner: usize, x: i32, y: i32, items: Vec<Item>) -> Self {
        let f = &res.fonts;
        let mut w = 200.0f32;
        let mut h = PAD * 2;
        for it in &items {
            match it {
                Item::Entry {
                    label, shortcut, ..
                } => {
                    w = w.max(
                        f.width(label, 13.0, Weight::Regular)
                            + f.width(shortcut, 13.0, Weight::Regular)
                            + 64.0,
                    );
                    h += ROW_H;
                }
                Item::Sep => h += SEP_H,
            }
        }
        DropMenu {
            owner,
            items,
            rect: Rectangle::new((x, y).into(), (w.ceil() as i32, h).into()),
            hover: None,
            layer: Layer::default(),
            opened: std::time::Instant::now(),
        }
    }

    fn row_at(&self, p: Point<f64, Logical>) -> Option<usize> {
        if !contains(self.rect, p) {
            return None;
        }
        let mut y = self.rect.loc.y + PAD;
        for (i, it) in self.items.iter().enumerate() {
            let h = if matches!(it, Item::Sep) {
                SEP_H
            } else {
                ROW_H
            };
            if (p.y as i32) >= y && (p.y as i32) < y + h {
                return matches!(it, Item::Entry { .. }).then_some(i);
            }
            y += h;
        }
        None
    }

    pub fn motion(&mut self, p: Point<f64, Logical>) {
        self.hover = self.row_at(p);
    }

    /// Returns Some(action) when an enabled entry was clicked.
    pub fn click(&self, p: Point<f64, Logical>) -> Option<Action> {
        match self.items.get(self.row_at(p)?)? {
            Item::Entry { action, .. } => action.clone(),
            Item::Sep => None,
        }
    }

    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        let key = hash_of((
            theme.dark,
            self.hover,
            self.items.len(),
            format!("{:?}", self.items),
        ));
        let items = &self.items;
        let hover = self.hover;
        let rect = self.rect;
        self.layer.update(key, rect, |p| {
            let w = rect.size.w as f32;
            let mut y = PAD as f32;
            for (i, it) in items.iter().enumerate() {
                match it {
                    Item::Sep => {
                        line(
                            p,
                            14.0,
                            y + SEP_H as f32 / 2.0,
                            w - 14.0,
                            y + SEP_H as f32 / 2.0,
                            1.0,
                            theme.separator(),
                        );
                        y += SEP_H as f32;
                    }
                    Item::Entry {
                        label,
                        shortcut,
                        action,
                    } => {
                        let enabled = action.is_some();
                        let hi = hover == Some(i) && enabled;
                        if hi {
                            fill_rrect(p, 5.0, y, w - 10.0, ROW_H as f32, 6.0, theme.accent());
                        }
                        let c = if hi {
                            Rgba::hex(0xffffff, 1.0)
                        } else if enabled {
                            theme.label()
                        } else {
                            theme.secondary().alpha(0.6)
                        };
                        res.fonts
                            .draw(p, label, 14.0, y + 15.5, 13.0, Weight::Regular, c);
                        let sw = res.fonts.width(shortcut, 13.0, Weight::Regular);
                        let sc = if hi { c } else { theme.secondary() };
                        res.fonts.draw(
                            p,
                            shortcut,
                            w - 14.0 - sw,
                            y + 15.5,
                            13.0,
                            Weight::Regular,
                            sc,
                        );
                        y += ROW_H as f32;
                    }
                }
            }
        });
        let t = super::ease_out(self.opened.elapsed().as_secs_f32() / 0.12);
        if let Some(e) = self.layer.element(r, t) {
            out.push(e);
        }
        out.push(glass.panel(rect, &theme.panel_glass(RADIUS)));
        out.push(glass.shadow(rect, RADIUS, t));
    }

    pub fn animating(&self) -> bool {
        self.opened.elapsed().as_secs_f32() < 0.15
    }
}
