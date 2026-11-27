//! Desktop widgets (glass cards on the wallpaper): clock, calendar, CPU /
//! memory, weather, battery and Up Next. Drag them anywhere (positions are
//! kept in ~/.local/state/wayhoe/widgets.toml); right-click the desktop for
//! the widget gallery.
use super::{
    control_center::Status,
    draw::{fill_circle, fill_rrect, line, stroke_path, tiny_skia::PathBuilder, Rgba, Weight},
    hash_of, GlassCtx, Layer, Resources, Theme, MENUBAR_H,
};
use crate::render::WayhoeElement;
use chrono::{Datelike, Timelike};
use smithay::{
    backend::renderer::gles::GlesRenderer,
    utils::{Logical, Point, Rectangle},
};
use std::{collections::HashMap, path::PathBuf, time::Instant};

/// Every widget kind with its gallery name and description.
pub const KINDS: &[(&str, &str, &str)] = &[
    ("clock", "Clock", "Analog clock"),
    ("calendar", "Calendar", "Today and this month"),
    ("upnext", "Up Next", "Coming events from your .ics calendars"),
    ("weather", "Weather", "Current weather (set weather_location)"),
    ("system", "System", "CPU and memory use"),
    ("battery", "Batteries", "Battery level"),
];

fn size_of(kind: &str) -> (i32, i32) {
    match kind {
        "calendar" | "upnext" => (WIDE, SMALL),
        _ => (SMALL, SMALL),
    }
}

fn positions_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"));
    base.join("wayhoe/widgets.toml")
}

const SMALL: i32 = 158;
const WIDE: i32 = 338;
const GAP: i32 = 20;
const RADIUS: f32 = 24.0;

#[derive(Default)]
struct CpuSample {
    idle: u64,
    total: u64,
}

fn read_cpu() -> Option<CpuSample> {
    let s = std::fs::read_to_string("/proc/stat").ok()?;
    let v: Vec<u64> = s.lines().next()?.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    Some(CpuSample { idle: v.get(3)? + v.get(4).unwrap_or(&0), total: v.iter().sum() })
}

fn read_mem() -> Option<f32> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    let get = |k: &str| s.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)?.parse::<f32>().ok());
    let (t, a) = (get("MemTotal:")?, get("MemAvailable:")?);
    Some(1.0 - a / t)
}

pub struct Widgets {
    clock: Layer,
    calendar: Layer,
    system: Layer,
    weather_layer: Layer,
    battery: Layer,
    upnext: Layer,
    last_cpu: CpuSample,
    cpu: f32,
    mem: f32,
    sampled: Option<Instant>,
    weather: super::weather::Weather,
    events: Vec<super::ics::Series>,
    events_read: Option<Instant>,
    /// saved top-left corners by kind
    positions: HashMap<String, [i32; 2]>,
    /// where each widget was drawn last frame (hit testing)
    pub rects: Vec<(String, Rectangle<i32, Logical>)>,
    /// kind being dragged and the grab offset inside it
    pub drag: Option<(String, Point<f64, Logical>)>,
}

impl Default for Widgets {
    fn default() -> Self {
        let positions = std::fs::read_to_string(positions_path()).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default();
        Widgets {
            clock: Layer::default(),
            calendar: Layer::default(),
            system: Layer::default(),
            weather_layer: Layer::default(),
            battery: Layer::default(),
            upnext: Layer::default(),
            last_cpu: CpuSample::default(),
            cpu: 0.0,
            mem: 0.0,
            sampled: None,
            weather: Default::default(),
            events: vec![],
            events_read: None,
            positions,
            rects: vec![],
            drag: None,
        }
    }
}

fn ring(p: &mut resvg::tiny_skia::Pixmap, cx: f32, cy: f32, r: f32, v: f32, c: Rgba, track: Rgba) {
    let mut t = PathBuilder::new();
    t.push_circle(cx, cy, r);
    if let Some(path) = t.finish() {
        stroke_path(p, &path, 7.0, track);
    }
    let steps = (64.0 * v.clamp(0.0, 1.0)) as i32;
    if steps > 0 {
        let mut pb = PathBuilder::new();
        for i in 0..=steps {
            let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * v * i as f32 / steps as f32;
            let (x, y) = (cx + r * a.cos(), cy + r * a.sin());
            if i == 0 { pb.move_to(x, y) } else { pb.line_to(x, y) }
        }
        if let Some(path) = pb.finish() {
            stroke_path(p, &path, 7.0, c);
        }
    }
}

impl Widgets {
    /// Starts dragging the widget under `p`; true if there was one.
    pub fn press(&mut self, p: Point<f64, Logical>) -> bool {
        let hit = self.rects.iter().rev().find(|(_, r)| r.to_f64().contains(p)).cloned();
        match hit {
            Some((kind, r)) => {
                self.drag = Some((kind, p - r.loc.to_f64()));
                true
            }
            None => false,
        }
    }

    pub fn motion(&mut self, p: Point<f64, Logical>) -> bool {
        let Some((kind, off)) = self.drag.clone() else { return false };
        let loc = p - off;
        self.positions.insert(kind, [loc.x.round() as i32, (loc.y.round() as i32).max(MENUBAR_H + 4)]);
        true
    }

    pub fn release(&mut self) {
        if self.drag.take().is_some() {
            if let Ok(text) = toml::to_string(&self.positions) {
                let path = positions_path();
                if let Some(d) = path.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let _ = std::fs::write(path, text);
            }
        }
    }

    /// Default left-to-right flow, then saved positions.
    fn layout(&self, kinds: &[String]) -> Vec<(String, Rectangle<i32, Logical>)> {
        let mut x = 24;
        let mut out = vec![];
        for k in kinds {
            if !KINDS.iter().any(|(id, ..)| id == k) {
                continue;
            }
            let (w, h) = size_of(k);
            let loc = self.positions.get(k).map(|p| Point::from((p[0], p[1]))).unwrap_or_else(|| (x, MENUBAR_H + 20).into());
            out.push((k.clone(), Rectangle::new(loc, (w, h).into())));
            x += w + GAP;
        }
        out
    }

    fn sample(&mut self) {
        if self.sampled.map(|t| t.elapsed().as_secs() < 2).unwrap_or(false) {
            return;
        }
        self.sampled = Some(Instant::now());
        if let Some(c) = read_cpu() {
            let (dt, di) = (c.total.saturating_sub(self.last_cpu.total), c.idle.saturating_sub(self.last_cpu.idle));
            if dt > 0 && self.last_cpu.total > 0 {
                self.cpu = 1.0 - di as f32 / dt as f32;
            }
            self.last_cpu = c;
        }
        self.mem = read_mem().unwrap_or(0.0);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(&mut self, r: &mut GlesRenderer, res: &Resources, theme: Theme, kinds: &[String], cfg: &crate::config::Config, st: &Status, glass: &GlassCtx, out: &mut Vec<WayhoeElement>) {
        let now = chrono::Local::now();
        let f = &res.fonts;
        let fg = theme.label();
        let sub = theme.secondary();
        self.rects = self.layout(kinds);
        // the dragged widget is drawn last (on top)
        let mut order = self.rects.clone();
        if let Some((k, _)) = &self.drag {
            if let Some(i) = order.iter().position(|(o, _)| o == k) {
                let d = order.remove(i);
                order.push(d);
            }
        }
        for (kind, rect) in order.into_iter().rev() {
            match kind.as_str() {
                "clock" => {
                    let (h, m, s) = (now.hour() % 12, now.minute(), now.second());
                    self.clock.update(hash_of((theme.dark, h, m, s)), rect, |p| {
                        let c = SMALL as f32 / 2.0;
                        let face = if theme.dark { Rgba::hex(0x1c1c1e, 0.9) } else { Rgba::hex(0xffffff, 0.92) };
                        fill_circle(p, c, c, c - 12.0, face);
                        for i in 0..12 {
                            let a = i as f32 / 12.0 * std::f32::consts::TAU;
                            let num = if i == 0 { 12 } else { i }.to_string();
                            let (nx, ny) = (c + (c - 28.0) * a.sin(), c - (c - 28.0) * a.cos());
                            let nw = f.width(&num, 12.0, Weight::Medium);
                            f.draw(p, &num, nx - nw / 2.0, ny + 4.5, 12.0, Weight::Medium, fg);
                        }
                        let hand = |p: &mut resvg::tiny_skia::Pixmap, frac: f32, len: f32, w: f32, col: Rgba| {
                            let a = frac * std::f32::consts::TAU;
                            line(p, c, c, c + len * a.sin(), c - len * a.cos(), w, col);
                        };
                        hand(p, (h as f32 + m as f32 / 60.0) / 12.0, 30.0, 4.0, fg);
                        hand(p, (m as f32 + s as f32 / 60.0) / 60.0, 46.0, 3.0, fg);
                        hand(p, s as f32 / 60.0, 52.0, 1.2, Rgba::hex(0xff9500, 1.0));
                        fill_circle(p, c, c, 3.5, Rgba::hex(0xff9500, 1.0));
                    });
                    if let Some(e) = self.clock.element(r, 1.0) {
                        out.push(e);
                    }
                    out.push(glass.panel(rect, &theme.glass(RADIUS)));
                }
                "calendar" => {
                    let day = now.day();
                    self.calendar.update(hash_of((theme.dark, now.year(), now.month(), day)), rect, |p| {
                        let red = Rgba::hex(0xff3b30, 1.0);
                        f.draw(p, &now.format("%A").to_string().to_uppercase(), 18.0, 30.0, 12.0, Weight::Bold, red);
                        f.draw(p, &day.to_string(), 16.0, 90.0, 54.0, Weight::Regular, fg);
                        f.draw(p, &now.format("%B").to_string(), 18.0, 130.0, 13.0, Weight::Semibold, sub);
                        // month grid, weeks start on Monday
                        let first = now.with_day(1).unwrap();
                        let offset = first.weekday().num_days_from_monday() as i32;
                        let days = (1..=31).take_while(|d| now.with_day(*d).is_some()).count() as i32;
                        let (gx, gy, cw, ch) = (150.0, 26.0, 25.0, 19.0);
                        for (i, wd) in ["M", "T", "W", "T", "F", "S", "S"].iter().enumerate() {
                            let w = f.width(wd, 10.0, Weight::Semibold);
                            f.draw(p, wd, gx + i as f32 * cw + (cw - w) / 2.0, gy, 10.0, Weight::Semibold, sub);
                        }
                        for d in 1..=days {
                            let k = d - 1 + offset;
                            let (cx, cy) = (gx + (k % 7) as f32 * cw, gy + 8.0 + (k / 7) as f32 * ch);
                            let label = d.to_string();
                            let w = f.width(&label, 11.0, Weight::Medium);
                            let today = d as u32 == day;
                            if today {
                                fill_circle(p, cx + cw / 2.0, cy + 9.0, 9.0, red);
                            }
                            f.draw(p, &label, cx + (cw - w) / 2.0, cy + 13.0, 11.0, Weight::Medium, if today { Rgba::hex(0xffffff, 1.0) } else { fg });
                        }
                    });
                    if let Some(e) = self.calendar.element(r, 1.0) {
                        out.push(e);
                    }
                    out.push(glass.panel(rect, &theme.glass(RADIUS)));
                }
                "system" => {
                    self.sample();
                    let (cpu, mem) = (self.cpu, self.mem);
                    self.system.update(hash_of((theme.dark, (cpu * 100.0) as i32, (mem * 100.0) as i32)), rect, |p| {
                        let track = theme.separator();
                        ring(p, 44.0, 64.0, 24.0, cpu, Rgba::hex(0x30d158, 1.0), track);
                        ring(p, 114.0, 64.0, 24.0, mem, Rgba::hex(0x0a84ff, 1.0), track);
                        for (cx, v, l) in [(44.0, cpu, "CPU"), (114.0, mem, "Memory")] {
                            let t = format!("{}%", (v * 100.0).round() as i32);
                            let w = f.width(&t, 12.0, Weight::Semibold);
                            f.draw(p, &t, cx - w / 2.0, 68.5, 12.0, Weight::Semibold, fg);
                            let lw = f.width(l, 11.0, Weight::Medium);
                            f.draw(p, l, cx - lw / 2.0, 118.0, 11.0, Weight::Medium, sub);
                        }
                    });
                    if let Some(e) = self.system.element(r, 1.0) {
                        out.push(e);
                    }
                    out.push(glass.panel(rect, &theme.glass(RADIUS)));
                }
                "weather" => {
                    let now_w = self.weather.get(&cfg.weather_location);
                    let unset = cfg.weather_location.trim().is_empty();
                    self.weather_layer.update(hash_of((theme.dark, &now_w, unset)), rect, |p| {
                        match &now_w {
                            Some(w) => {
                                let (text, glyph) = super::weather::describe(w.code);
                                f.draw(p, &f.ellipsize(&w.place, 13.0, Weight::Semibold, 130.0), 16.0, 28.0, 13.0, Weight::Semibold, fg);
                                f.draw(p, &format!("{}°", w.temp), 14.0, 76.0, 40.0, Weight::Regular, fg);
                                weather_glyph(p, 128.0, 30.0, glyph);
                                f.draw(p, text, 16.0, 118.0, 12.0, Weight::Medium, fg);
                                f.draw(p, &format!("H:{}°  L:{}°", w.high, w.low), 16.0, 136.0, 12.0, Weight::Medium, sub);
                            }
                            None => {
                                weather_glyph(p, 79.0, 52.0, 1);
                                let msg = if unset { "Set weather_location" } else { "Loading…" };
                                let mw = f.width(msg, 11.0, Weight::Medium);
                                f.draw(p, msg, (SMALL as f32 - mw) / 2.0, 112.0, 11.0, Weight::Medium, sub);
                            }
                        }
                    });
                    if let Some(e) = self.weather_layer.element(r, 1.0) {
                        out.push(e);
                    }
                    out.push(glass.panel(rect, &theme.glass(RADIUS)));
                }
                "battery" => {
                    let bat = st.battery;
                    self.battery.update(hash_of((theme.dark, bat)), rect, |p| {
                        let track = theme.separator();
                        match bat {
                            Some((pct, charging)) => {
                                let c = if pct <= 20 && !charging { Rgba::hex(0xff3b30, 1.0) } else { Rgba::hex(0x30d158, 1.0) };
                                ring(p, 79.0, 70.0, 36.0, pct as f32 / 100.0, c, track);
                                let t = format!("{pct}%");
                                let w = f.width(&t, 16.0, Weight::Semibold);
                                f.draw(p, &t, 79.0 - w / 2.0, 76.0, 16.0, Weight::Semibold, fg);
                                let l = if charging { "Charging" } else { "Battery" };
                                let lw = f.width(l, 11.0, Weight::Medium);
                                f.draw(p, l, 79.0 - lw / 2.0, 134.0, 11.0, Weight::Medium, sub);
                            }
                            None => {
                                // a plug: no battery in this machine
                                fill_rrect(p, 66.0, 50.0, 26.0, 30.0, 6.0, sub);
                                fill_rrect(p, 70.0, 38.0, 4.0, 14.0, 2.0, sub);
                                fill_rrect(p, 84.0, 38.0, 4.0, 14.0, 2.0, sub);
                                fill_rrect(p, 77.0, 80.0, 4.0, 16.0, 2.0, sub);
                                let l = "Power Adapter";
                                let lw = f.width(l, 11.0, Weight::Medium);
                                f.draw(p, l, 79.0 - lw / 2.0, 126.0, 11.0, Weight::Medium, sub);
                            }
                        }
                    });
                    if let Some(e) = self.battery.element(r, 1.0) {
                        out.push(e);
                    }
                    out.push(glass.panel(rect, &theme.glass(RADIUS)));
                }
                "upnext" => {
                    // calendars are re-read every 5 minutes
                    if self.events_read.map(|t| t.elapsed().as_secs() > 300).unwrap_or(true) || (self.events.is_empty() && self.events_read.map(|t| t.elapsed().as_secs() > 5).unwrap_or(true)) {
                        self.events = super::ics::load(&cfg.calendars);
                        self.events_read = Some(Instant::now());
                    }
                    let up = super::ics::upcoming(&self.events, now, 7, 3);
                    let day = now.date_naive();
                    self.upnext.update(hash_of((theme.dark, &up, now.minute() / 5, day)), rect, |p| {
                        f.draw(p, "UP NEXT", 18.0, 30.0, 12.0, Weight::Bold, Rgba::hex(0xff3b30, 1.0));
                        if up.is_empty() {
                            f.draw(p, "No upcoming events", 18.0, 84.0, 14.0, Weight::Medium, sub);
                            return;
                        }
                        for (i, e) in up.iter().enumerate() {
                            let y = 58.0 + i as f32 * 36.0;
                            fill_rrect(p, 18.0, y - 12.0, 3.0, 28.0, 1.5, theme.accent());
                            f.draw(p, &f.ellipsize(&e.title, 13.0, Weight::Semibold, (WIDE - 50) as f32), 28.0, y, 13.0, Weight::Semibold, fg);
                            let d = e.start.date_naive();
                            let when = match (d == day, (d - day).num_days(), e.all_day) {
                                (true, _, true) => "Today · All day".to_string(),
                                (true, _, false) => format!("Today · {}", e.start.format("%H:%M")),
                                (_, 1, true) => "Tomorrow · All day".into(),
                                (_, 1, false) => format!("Tomorrow · {}", e.start.format("%H:%M")),
                                (_, _, true) => e.start.format("%A").to_string(),
                                _ => e.start.format("%A · %H:%M").to_string(),
                            };
                            f.draw(p, &when, 28.0, y + 15.0, 11.0, Weight::Medium, sub);
                        }
                    });
                    if let Some(e) = self.upnext.element(r, 1.0) {
                        out.push(e);
                    }
                    out.push(glass.panel(rect, &theme.glass(RADIUS)));
                }
                _ => {}
            }
        }
    }
}

/// Small weather pictogram centred at (cx, cy): 0 sun, 1 partly, 2 cloud, 3 rain, 4 snow, 5 storm, 6 fog.
fn weather_glyph(p: &mut resvg::tiny_skia::Pixmap, cx: f32, cy: f32, kind: u8) {
    let sun = Rgba::hex(0xffcc00, 1.0);
    let cloud = Rgba::hex(0xffffff, 0.95);
    let grey = Rgba::hex(0x8e8e93, 1.0);
    let cloud_at = |p: &mut resvg::tiny_skia::Pixmap, x: f32, y: f32, c: Rgba| {
        fill_circle(p, x - 8.0, y + 2.0, 8.0, c);
        fill_circle(p, x + 2.0, y - 3.0, 10.0, c);
        fill_circle(p, x + 11.0, y + 3.0, 7.0, c);
        fill_rrect(p, x - 16.0, y + 2.0, 34.0, 9.0, 4.5, c);
    };
    match kind {
        0 => {
            fill_circle(p, cx, cy, 11.0, sun);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                line(p, cx + 15.0 * a.cos(), cy + 15.0 * a.sin(), cx + 19.0 * a.cos(), cy + 19.0 * a.sin(), 2.0, sun);
            }
        }
        1 => {
            fill_circle(p, cx - 6.0, cy - 6.0, 10.0, sun);
            cloud_at(p, cx + 2.0, cy + 2.0, cloud);
        }
        6 => {
            for i in 0..3 {
                fill_rrect(p, cx - 16.0, cy - 8.0 + i as f32 * 7.0, 32.0, 3.0, 1.5, grey);
            }
        }
        _ => {
            cloud_at(p, cx, cy - 4.0, if kind == 2 { cloud } else { grey });
            let drop = Rgba::hex(0x0a84ff, 1.0);
            for i in 0..3 {
                let x = cx - 10.0 + i as f32 * 9.0;
                match kind {
                    3 => line(p, x, cy + 12.0, x - 3.0, cy + 19.0, 2.0, drop),
                    4 => fill_circle(p, x, cy + 15.0, 2.2, cloud),
                    5 if i == 1 => {
                        line(p, x + 2.0, cy + 10.0, x - 3.0, cy + 17.0, 2.2, sun);
                        line(p, x - 3.0, cy + 17.0, x + 3.0, cy + 17.0, 2.2, sun);
                        line(p, x + 3.0, cy + 17.0, x - 2.0, cy + 24.0, 2.2, sun);
                    }
                    _ => {}
                }
            }
        }
    }
}

/// "Edit Widgets…": every widget with a switch.
pub struct Gallery {
    pub rect: Rectangle<i32, Logical>,
    rows: Vec<(&'static str, Rectangle<i32, Logical>)>,
    layer: Layer,
    opened: Instant,
}

const GW: i32 = 440;
const GROW: i32 = 58;

impl Gallery {
    pub fn new(out: (i32, i32)) -> Self {
        let h = 64 + KINDS.len() as i32 * GROW + 16;
        let rect = Rectangle::new(((out.0 - GW) / 2, (out.1 - h) / 2).into(), (GW, h).into());
        let rows = KINDS.iter().enumerate().map(|(i, (id, ..))| (*id, Rectangle::new((rect.loc.x + 12, rect.loc.y + 64 + i as i32 * GROW).into(), (GW - 24, GROW - 6).into()))).collect();
        Gallery { rect, rows, layer: Layer::default(), opened: Instant::now() }
    }

    /// A click: Some(new widget list) when a switch flipped.
    pub fn click(&self, p: Point<f64, Logical>, current: &[String]) -> Option<Vec<String>> {
        let (id, _) = self.rows.iter().find(|(_, r)| r.to_f64().contains(p))?;
        let mut v: Vec<String> = current.to_vec();
        match v.iter().position(|k| k == id) {
            Some(i) => {
                v.remove(i);
            }
            None => v.push(id.to_string()),
        }
        Some(v)
    }

    pub fn animating(&self) -> bool {
        self.opened.elapsed().as_secs_f32() < 0.25
    }

    pub fn render(&mut self, r: &mut GlesRenderer, res: &Resources, theme: Theme, current: &[String], glass: &GlassCtx, out: &mut Vec<WayhoeElement>) {
        let rect = self.rect;
        let rows = self.rows.clone();
        self.layer.update(hash_of((theme.dark, current)), rect, |p| {
            let f = &res.fonts;
            f.draw(p, "Widgets", 24.0, 40.0, 20.0, Weight::Bold, theme.label());
            for (i, (id, name, desc)) in KINDS.iter().enumerate() {
                let r = rows[i].1;
                let (x, y, w, h) = ((r.loc.x - rect.loc.x) as f32, (r.loc.y - rect.loc.y) as f32, r.size.w as f32, r.size.h as f32);
                fill_rrect(p, x, y, w, h, 14.0, theme.tile());
                f.draw(p, name, x + 16.0, y + 22.0, 14.0, Weight::Semibold, theme.label());
                f.draw(p, &f.ellipsize(desc, 12.0, Weight::Regular, w - 100.0), x + 16.0, y + 40.0, 12.0, Weight::Regular, theme.secondary());
                let on = current.iter().any(|k| k == id);
                let (tx, ty) = (x + w - 62.0, y + (h - 26.0) / 2.0);
                fill_rrect(p, tx, ty, 46.0, 26.0, 13.0, if on { Rgba::hex(0x30d158, 1.0) } else { theme.separator() });
                fill_circle(p, if on { tx + 33.0 } else { tx + 13.0 }, ty + 13.0, 11.0, Rgba::hex(0xffffff, 1.0));
            }
        });
        let t = super::ease_out(self.opened.elapsed().as_secs_f32() / 0.2);
        if let Some(e) = self.layer.element(r, t) {
            out.push(e);
        }
        let mut style = theme.panel_glass(26.0);
        style.alpha = t;
        out.push(glass.panel(rect, &style));
        out.push(glass.shadow(rect, 26.0, t));
    }
}
