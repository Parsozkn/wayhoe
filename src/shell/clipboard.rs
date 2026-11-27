//! Clipboard history (Super+Shift+V): recent text copies, newest first.
use super::{
    contains,
    draw::{fill_rrect, Rgba, Weight},
    hash_of, GlassCtx, Layer, Resources, Theme,
};
use crate::render::WayhoeElement;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    input::keyboard::{keysyms as ks, Keysym},
    utils::{Logical, Point, Rectangle},
};

pub const MAX: usize = 30;
const W: i32 = 520;
const ROW: i32 = 40;
const SHOWN: usize = 10;

/// Adds a copy to the history (deduplicated, newest first).
pub fn remember(history: &mut Vec<String>, text: String) {
    let t = text.trim_end_matches('\0').to_string();
    if t.trim().is_empty() || t.len() > 100_000 {
        return;
    }
    history.retain(|h| *h != t);
    history.insert(0, t);
    history.truncate(MAX);
}

pub struct Picker {
    pub selected: usize,
    pub rect: Rectangle<i32, Logical>,
    rows: Vec<Rectangle<i32, Logical>>,
    layer: Layer,
}

impl Picker {
    pub fn new() -> Self {
        Picker {
            selected: 0,
            rect: Rectangle::default(),
            rows: vec![],
            layer: Layer::default(),
        }
    }

    /// Some(Some(i)) = paste entry i, Some(None) = close, None = keep open.
    pub fn key(&mut self, sym: Keysym, len: usize) -> Option<Option<usize>> {
        match sym.raw() {
            ks::KEY_Escape => Some(None),
            ks::KEY_Return | ks::KEY_KP_Enter => Some((len > 0).then_some(self.selected)),
            ks::KEY_Down | ks::KEY_Tab => {
                self.selected = (self.selected + 1).min(len.min(SHOWN).saturating_sub(1));
                None
            }
            ks::KEY_Up => {
                self.selected = self.selected.saturating_sub(1);
                None
            }
            _ => None,
        }
    }

    pub fn click(&self, p: Point<f64, Logical>) -> Option<Option<usize>> {
        if !contains(self.rect, p) {
            return Some(None);
        }
        self.rows.iter().position(|r| contains(*r, p)).map(Some)
    }

    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        size: (i32, i32),
        history: &[String],
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        let n = history.len().min(SHOWN);
        let h = 44 + (n.max(1) as i32) * ROW + 10;
        self.rect = Rectangle::new(((size.0 - W) / 2, size.1 / 4).into(), (W, h).into());
        self.rows = (0..n)
            .map(|i| {
                Rectangle::new(
                    (self.rect.loc.x + 8, self.rect.loc.y + 44 + i as i32 * ROW).into(),
                    (W - 16, ROW).into(),
                )
            })
            .collect();
        let items: Vec<String> = history
            .iter()
            .take(n)
            .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        let sel = self.selected.min(n.saturating_sub(1));
        self.layer
            .update(hash_of((theme.dark, &items, sel)), self.rect, |p| {
                let f = &res.fonts;
                f.draw(
                    p,
                    "Clipboard",
                    16.0,
                    28.0,
                    15.0,
                    Weight::Bold,
                    theme.label(),
                );
                if items.is_empty() {
                    f.draw(
                        p,
                        "Nothing copied yet",
                        16.0,
                        72.0,
                        13.0,
                        Weight::Regular,
                        theme.secondary(),
                    );
                }
                for (i, t) in items.iter().enumerate() {
                    let y = 44.0 + i as f32 * ROW as f32;
                    if i == sel {
                        fill_rrect(p, 8.0, y, (W - 16) as f32, ROW as f32, 10.0, theme.accent());
                    }
                    let c = if i == sel {
                        Rgba::hex(0xffffff, 1.0)
                    } else {
                        theme.label()
                    };
                    let line = f.ellipsize(t, 13.0, Weight::Regular, (W - 40) as f32);
                    f.draw(p, &line, 20.0, y + 25.0, 13.0, Weight::Regular, c);
                }
            });
        if let Some(e) = self.layer.element(r, 1.0) {
            out.push(e);
        }
        out.push(glass.panel(self.rect, &theme.panel_glass(22.0)));
        out.push(glass.shadow(self.rect, 22.0, 1.0));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn history_dedups_newest_first() {
        let mut h = vec![];
        super::remember(&mut h, "a".into());
        super::remember(&mut h, "b".into());
        super::remember(&mut h, "a".into());
        super::remember(&mut h, "   ".into());
        assert_eq!(h, vec!["a", "b"]);
    }
}
