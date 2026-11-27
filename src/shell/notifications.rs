//! Notification banners (top right) and the Notification Center list.
use super::{
    contains,
    draw::{blit, fill_circle, fill_rrect, line, wrap, Rgba, Weight},
    hash_of, GlassCtx, Layer, Resources, Theme, MENUBAR_H,
};
use crate::render::WayhoeElement;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    utils::{Logical, Point, Rectangle},
};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Notification {
    pub id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub has_default_action: bool,
    /// None = until dismissed
    pub expire: Option<Duration>,
    pub created: Instant,
    pub wall: chrono::DateTime<chrono::Local>,
    /// (action key, label), "default" excluded
    pub actions: Vec<(String, String)>,
}

pub const WIDTH: i32 = 344;
const RADIUS: f32 = 22.0;
const MAX_BANNERS: usize = 4;

struct Banner {
    n: Notification,
    layer: Layer,
    rect: Rectangle<i32, Logical>,
    leaving: Option<Instant>,
}

#[derive(Default)]
pub struct Notifications {
    banners: Vec<Banner>,
    pub history: Vec<Notification>,
    pub center_open: Option<Instant>,
    center_layer: Layer,
    pub center_rect: Rectangle<i32, Logical>,
    clear_rect: Rectangle<i32, Logical>,
    hover: Option<u32>,
    pub dnd: bool,
    /// inside the configured Do Not Disturb hours
    pub dnd_scheduled: bool,
}

/// Why a notification went away (freedesktop reason codes).
pub enum Closed {
    Expired(u32),
    Dismissed(u32),
    Invoked(u32),
    /// an action button (key) was clicked
    Action(u32, String),
}

const ACTION_H: i32 = 34;

fn body_lines(res: &Resources, n: &Notification) -> Vec<String> {
    wrap(
        &res.fonts,
        &n.body.replace('\n', " "),
        13.0,
        Weight::Regular,
        (WIDTH - 82) as f32,
        3,
    )
}

fn card_height(res: &Resources, n: &Notification) -> i32 {
    (16 + 18 + body_lines(res, n).len() as i32 * 17 + 14).max(66)
        + if n.actions.is_empty() { 0 } else { ACTION_H }
}

/// Action buttons: (x, width) inside the card, at most three.
fn action_slots(n: &Notification) -> Vec<(f32, f32)> {
    let k = n.actions.len().min(3) as f32;
    if k == 0.0 {
        return vec![];
    }
    let w = (WIDTH as f32 - 64.0 - 16.0 - (k - 1.0) * 8.0) / k;
    (0..k as usize)
        .map(|i| (64.0 + i as f32 * (w + 8.0), w))
        .collect()
}

fn ago(n: &Notification) -> String {
    let s = n.created.elapsed().as_secs();
    match s {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m ago", s / 60),
        _ => n.wall.format("%H:%M").to_string(),
    }
}

fn draw_card(
    p: &mut resvg::tiny_skia::Pixmap,
    res: &Resources,
    theme: Theme,
    n: &Notification,
    x: f32,
    y: f32,
    hover: bool,
) {
    let f = &res.fonts;
    let icon = res
        .icon(&n.app_icon, 64)
        .or_else(|| res.icon(&n.app_name.to_lowercase(), 64))
        .or_else(|| res.icon("dialog-information", 64));
    if let Some(icon) = icon {
        blit(p, &icon, x + 14.0, y + 14.0, 38.0, 38.0, 1.0);
    }
    let tx = x + 64.0;
    let time = ago(n);
    let tw = f.width(&time, 12.0, Weight::Regular);
    let title = if n.summary.is_empty() {
        n.app_name.clone()
    } else {
        n.summary.clone()
    };
    let title = f.ellipsize(
        &title,
        13.0,
        Weight::Semibold,
        WIDTH as f32 - 82.0 - tw - 8.0,
    );
    f.draw(
        p,
        &title,
        tx,
        y + 29.0,
        13.0,
        Weight::Semibold,
        theme.label(),
    );
    f.draw(
        p,
        &time,
        x + WIDTH as f32 - 16.0 - tw,
        y + 29.0,
        12.0,
        Weight::Regular,
        theme.secondary(),
    );
    for (i, l) in body_lines(res, n).iter().enumerate() {
        f.draw(
            p,
            l,
            tx,
            y + 46.0 + i as f32 * 17.0,
            13.0,
            Weight::Regular,
            theme.label().alpha(0.85),
        );
    }
    if !n.actions.is_empty() {
        let card_h = card_height(res, n) as f32;
        for ((ax, aw), (_, label)) in action_slots(n).into_iter().zip(&n.actions) {
            let by = y + card_h - ACTION_H as f32 - 4.0;
            fill_rrect(p, x + ax, by, aw, 26.0, 13.0, theme.tile().alpha(1.4));
            let l = f.ellipsize(label, 12.0, Weight::Medium, aw - 16.0);
            let lw = f.width(&l, 12.0, Weight::Medium);
            f.draw(
                p,
                &l,
                x + ax + (aw - lw) / 2.0,
                by + 17.5,
                12.0,
                Weight::Medium,
                theme.label(),
            );
        }
    }
    if hover {
        // close button, top-left like macOS
        let (cx, cy) = (x + 6.0, y + 6.0);
        let bg = if theme.dark {
            Rgba::hex(0x4a4a4c, 1.0)
        } else {
            Rgba::hex(0xffffff, 1.0)
        };
        fill_circle(p, cx, cy, 9.0, theme.separator());
        fill_circle(p, cx, cy, 8.5, bg);
        let g = theme.secondary();
        line(p, cx - 3.0, cy - 3.0, cx + 3.0, cy + 3.0, 1.4, g);
        line(p, cx - 3.0, cy + 3.0, cx + 3.0, cy - 3.0, 1.4, g);
    }
}

impl Notifications {
    pub fn push(&mut self, n: Notification) {
        // replaces_id: same id updates in place
        self.history.retain(|h| h.id != n.id);
        self.history.insert(0, n.clone());
        self.history.truncate(50);
        if let Some(b) = self.banners.iter_mut().find(|b| b.n.id == n.id) {
            b.n = n;
            return;
        }
        if !self.dnd && !self.dnd_scheduled {
            self.banners.insert(
                0,
                Banner {
                    n,
                    layer: Layer::default(),
                    rect: Rectangle::default(),
                    leaving: None,
                },
            );
        }
    }

    pub fn close(&mut self, id: u32) -> bool {
        let found =
            self.banners.iter().any(|b| b.n.id == id) || self.history.iter().any(|h| h.id == id);
        for b in self.banners.iter_mut().filter(|b| b.n.id == id) {
            b.leaving.get_or_insert_with(Instant::now);
        }
        self.history.retain(|h| h.id != id);
        found
    }

    pub fn animating(&self) -> bool {
        !self.banners.is_empty()
            || self
                .center_open
                .map(|t| t.elapsed().as_secs_f32() < 0.25)
                .unwrap_or(false)
    }

    /// Expire banners; returns closed ids.
    pub fn tick(&mut self) -> Vec<Closed> {
        let mut closed = vec![];
        for b in &mut self.banners {
            let expire = b.n.expire.unwrap_or(Duration::MAX);
            if b.leaving.is_none() && b.n.created.elapsed() > expire && self.hover != Some(b.n.id) {
                b.leaving = Some(Instant::now());
                closed.push(Closed::Expired(b.n.id));
            }
        }
        self.banners.retain(|b| {
            b.leaving
                .map(|t| t.elapsed().as_secs_f32() < 0.3)
                .unwrap_or(true)
        });
        self.banners.truncate(MAX_BANNERS + 2);
        closed
    }

    pub fn hit(&self, p: Point<f64, Logical>) -> bool {
        (self.center_open.is_some() && contains(self.center_rect, p))
            || self
                .banners
                .iter()
                .any(|b| b.leaving.is_none() && contains(b.rect, p))
    }

    pub fn motion(&mut self, p: Option<Point<f64, Logical>>) {
        self.hover = p.and_then(|p| {
            self.banners
                .iter()
                .find(|b| contains(b.rect, p))
                .map(|b| b.n.id)
        });
    }

    pub fn click(&mut self, p: Point<f64, Logical>) -> Option<Closed> {
        if self.center_open.is_some() && contains(self.center_rect, p) {
            if contains(self.clear_rect, p) {
                self.history.clear();
            }
            return None;
        }
        let b = self
            .banners
            .iter_mut()
            .find(|b| b.leaving.is_none() && contains(b.rect, p))?;
        b.leaving = Some(Instant::now());
        let id = b.n.id;
        let on_close = (p.x - b.rect.loc.x as f64).hypot(p.y - b.rect.loc.y as f64) < 14.0;
        let (lx, ly) = (p.x - b.rect.loc.x as f64, p.y - b.rect.loc.y as f64);
        if !on_close && ly >= (b.rect.size.h - ACTION_H - 4) as f64 {
            for ((ax, aw), (key, _)) in action_slots(&b.n).into_iter().zip(&b.n.actions) {
                if lx >= ax as f64 && lx <= (ax + aw) as f64 {
                    return Some(Closed::Action(id, key.clone()));
                }
            }
        }
        Some(if on_close || !b.n.has_default_action {
            Closed::Dismissed(id)
        } else {
            Closed::Invoked(id)
        })
    }

    pub fn render(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        width: i32,
        top_offset: i32,
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        let x = width - WIDTH - 10;
        if let Some(opened) = self.center_open {
            self.render_center(r, res, theme, x, opened, glass, out);
            return;
        }
        let mut y = MENUBAR_H + 8 + top_offset;
        let hover = self.hover;
        for b in self.banners.iter_mut().take(MAX_BANNERS) {
            let h = card_height(res, &b.n);
            let t_in = super::ease_out(b.n.created.elapsed().as_secs_f32() / 0.35);
            let t_out = b
                .leaving
                .map(|t| super::ease_out(t.elapsed().as_secs_f32() / 0.25))
                .unwrap_or(0.0);
            let slide =
                ((1.0 - t_in) * (WIDTH as f32 + 20.0) + t_out * (WIDTH as f32 + 20.0)) as i32;
            b.rect = Rectangle::new((x + slide, y).into(), (WIDTH, h).into());
            let n = b.n.clone();
            let hv = hover == Some(n.id);
            b.layer.update(
                hash_of((theme.dark, n.id, &n.summary, &n.body, ago(&n), hv)),
                b.rect,
                |p| {
                    draw_card(p, res, theme, &n, 0.0, 0.0, hv);
                },
            );
            let alpha = 1.0 - t_out;
            if let Some(e) = b.layer.element(r, alpha) {
                out.push(e);
            }
            let mut style = theme.panel_glass(RADIUS);
            style.alpha = alpha;
            out.push(glass.panel(b.rect, &style));
            out.push(glass.shadow(b.rect, RADIUS, alpha * 0.8));
            y += h + 8;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_center(
        &mut self,
        r: &mut GlesRenderer,
        res: &Resources,
        theme: Theme,
        x: i32,
        opened: Instant,
        glass: &GlassCtx,
        out: &mut Vec<WayhoeElement>,
    ) {
        // one group per app, newest app first; newest first inside a group
        let mut order: Vec<&str> = vec![];
        for n in &self.history {
            if !order.contains(&n.app_name.as_str()) {
                order.push(n.app_name.as_str());
            }
        }
        let mut grouped: Vec<Notification> = vec![];
        for app in order {
            grouped.extend(self.history.iter().filter(|n| n.app_name == app).cloned());
        }
        self.history = grouped;
        let heights: Vec<i32> = self
            .history
            .iter()
            .take(8)
            .map(|n| card_height(res, n))
            .collect();
        // an app-name header starts each group of consecutive notifications
        let headers: Vec<bool> = self
            .history
            .iter()
            .take(8)
            .enumerate()
            .map(|(i, n)| i == 0 || self.history[i - 1].app_name != n.app_name)
            .collect();
        let list_h: i32 = heights.iter().map(|h| h + 8).sum::<i32>()
            + headers.iter().filter(|h| **h).count() as i32 * 22;
        let h = 44 + list_h.max(60) + 8;
        let t = super::ease_out(opened.elapsed().as_secs_f32() / 0.22);
        let slide = ((1.0 - t) * 30.0) as i32;
        self.center_rect = Rectangle::new((x + slide, MENUBAR_H + 8).into(), (WIDTH, h).into());
        self.clear_rect = Rectangle::new(
            (
                self.center_rect.loc.x + WIDTH - 90,
                self.center_rect.loc.y + 6,
            )
                .into(),
            (84, 28).into(),
        );
        let hist: Vec<Notification> = self.history.iter().take(8).cloned().collect();
        let key = hash_of((
            theme.dark,
            hist.iter().map(|n| (n.id, ago(n))).collect::<Vec<_>>(),
        ));
        self.center_layer.update(key, self.center_rect, |p| {
            let f = &res.fonts;
            f.draw(
                p,
                "Notification Center",
                16.0,
                26.0,
                15.0,
                Weight::Bold,
                theme.label(),
            );
            if !hist.is_empty() {
                let cw = f.width("Clear All", 12.0, Weight::Medium);
                fill_rrect(
                    p,
                    WIDTH as f32 - 16.0 - cw - 20.0,
                    10.0,
                    cw + 20.0,
                    22.0,
                    11.0,
                    theme.tile(),
                );
                f.draw(
                    p,
                    "Clear All",
                    WIDTH as f32 - 26.0 - cw,
                    25.0,
                    12.0,
                    Weight::Medium,
                    theme.label(),
                );
            }
            let mut y = 44.0;
            if hist.is_empty() {
                let msg = "No Notifications";
                let w = f.width(msg, 13.0, Weight::Regular);
                f.draw(
                    p,
                    msg,
                    (WIDTH as f32 - w) / 2.0,
                    y + 34.0,
                    13.0,
                    Weight::Regular,
                    theme.secondary(),
                );
            }
            for ((n, ch), head) in hist.iter().zip(&heights).zip(&headers) {
                if *head {
                    f.draw(
                        p,
                        &n.app_name.to_uppercase(),
                        16.0,
                        y + 14.0,
                        11.0,
                        Weight::Semibold,
                        theme.secondary(),
                    );
                    y += 22.0;
                }
                fill_rrect(
                    p,
                    8.0,
                    y,
                    WIDTH as f32 - 16.0,
                    *ch as f32,
                    16.0,
                    theme.tile(),
                );
                draw_card(p, res, theme, n, 0.0, y, false);
                y += (*ch + 8) as f32;
            }
        });
        if let Some(e) = self.center_layer.element(r, t) {
            out.push(e);
        }
        let mut style = theme.panel_glass(RADIUS + 4.0);
        style.alpha = t;
        out.push(glass.panel(self.center_rect, &style));
        out.push(glass.shadow(self.center_rect, RADIUS + 4.0, t));
    }
}
