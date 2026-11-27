//! Server-side title bar with traffic-light buttons.
use super::{
    draw::{fill_circle, line, rrect, tiny_skia::Pixmap, Rgba, Weight},
    Resources, Theme,
};

pub const TITLEBAR_H: i32 = 30;
const LIGHT_R: f32 = 6.0;
const LIGHT_X0: f32 = 20.0;
const LIGHT_GAP: f32 = 20.0;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Button {
    Close,
    Minimize,
    Zoom,
}

/// Which button (if any) is at title-bar-local `x, y`.
pub fn button_at(x: f64, y: f64) -> Option<Button> {
    let cy = TITLEBAR_H as f64 / 2.0;
    [Button::Close, Button::Minimize, Button::Zoom]
        .into_iter()
        .enumerate()
        .find(|(i, _)| {
            let cx = LIGHT_X0 as f64 + *i as f64 * LIGHT_GAP as f64;
            (x - cx).powi(2) + (y - cy).powi(2) <= (LIGHT_R as f64 + 3.0).powi(2)
        })
        .map(|(_, b)| b)
}

/// Whether the pointer is over the button group (macOS shows all glyphs then).
pub fn over_buttons(x: f64, y: f64) -> bool {
    x >= LIGHT_X0 as f64 - 10.0
        && x <= LIGHT_X0 as f64 + 2.0 * LIGHT_GAP as f64 + 10.0
        && (y - TITLEBAR_H as f64 / 2.0).abs() < 10.0
}

pub fn draw_titlebar(
    p: &mut Pixmap,
    res: &Resources,
    theme: Theme,
    title: &str,
    focused: bool,
    hover: bool,
    radius: f32,
) {
    let (w, h) = super::draw::logical_size(p);
    // top corners rounded, bottom square (window body continues below)
    if let Some(path) = rrect(0.0, 0.0, w, h + radius * 2.0, radius) {
        let mut paint = theme.window_bg().paint();
        paint.anti_alias = true;
        p.fill_path(
            &path,
            &paint,
            resvg::tiny_skia::FillRule::Winding,
            super::draw::xf(),
            None,
        );
    }
    let cy = h / 2.0;
    let colors = [0xff5f57, 0xfebc2e, 0x28c840];
    let rims = [0xe2463f, 0xe1a116, 0x14ae2c];
    for i in 0..3 {
        let cx = LIGHT_X0 + i as f32 * LIGHT_GAP;
        if focused || hover {
            fill_circle(p, cx, cy, LIGHT_R, Rgba::hex(rims[i], 1.0));
            fill_circle(p, cx, cy, LIGHT_R - 0.5, Rgba::hex(colors[i], 1.0));
        } else {
            let c = if theme.dark {
                Rgba::hex(0x5a5a5c, 1.0)
            } else {
                Rgba::hex(0xd1d1d3, 1.0)
            };
            fill_circle(p, cx, cy, LIGHT_R, c);
        }
        if hover {
            let g = Rgba::hex(0x000000, 0.55);
            match i {
                0 => {
                    line(p, cx - 2.6, cy - 2.6, cx + 2.6, cy + 2.6, 1.2, g);
                    line(p, cx - 2.6, cy + 2.6, cx + 2.6, cy - 2.6, 1.2, g);
                }
                1 => line(p, cx - 3.2, cy, cx + 3.2, cy, 1.3, g),
                _ => {
                    // two little triangles pointing to opposite corners
                    let mut pb = resvg::tiny_skia::PathBuilder::new();
                    pb.move_to(cx - 3.0, cy - 3.0);
                    pb.line_to(cx + 1.6, cy - 3.0);
                    pb.line_to(cx - 3.0, cy + 1.6);
                    pb.close();
                    pb.move_to(cx + 3.0, cy + 3.0);
                    pb.line_to(cx - 1.6, cy + 3.0);
                    pb.line_to(cx + 3.0, cy - 1.6);
                    pb.close();
                    if let Some(path) = pb.finish() {
                        p.fill_path(
                            &path,
                            &g.paint(),
                            resvg::tiny_skia::FillRule::Winding,
                            super::draw::xf(),
                            None,
                        );
                    }
                }
            }
        }
    }
    let fonts = &res.fonts;
    let size = 13.0;
    let left = LIGHT_X0 + 2.0 * LIGHT_GAP + 20.0;
    let max = (w - 2.0 * left).max(0.0);
    let t = fonts.ellipsize(title, size, Weight::Semibold, max);
    let tw = fonts.width(&t, size, Weight::Semibold);
    let color = if focused {
        theme.label()
    } else {
        theme.secondary()
    };
    fonts.draw(
        p,
        &t,
        ((w - tw) / 2.0).max(left),
        cy + 4.5,
        size,
        Weight::Semibold,
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn buttons_hit() {
        let cy = TITLEBAR_H as f64 / 2.0;
        assert_eq!(button_at(20.0, cy), Some(Button::Close));
        assert_eq!(button_at(40.0, cy), Some(Button::Minimize));
        assert_eq!(button_at(60.0, cy), Some(Button::Zoom));
        assert_eq!(button_at(100.0, cy), None);
    }
}
