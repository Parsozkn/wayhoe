//! Frame timing: CPU time per frame (scene + submit), frame intervals and
//! dropped frames while animating. `wayhoe msg fps` shows a HUD,
//! `wayhoe msg frame-stats` prints the numbers.
use std::{collections::VecDeque, time::Instant};

const KEEP: usize = 600;

#[derive(Default)]
pub struct FrameStats {
    started: Option<Instant>,
    last_end: Option<Instant>,
    render_ms: VecDeque<f32>,
    interval_ms: VecDeque<f32>,
    pub frames: u64,
    pub dropped: u64,
    pub hud: bool,
    /// the previous frame asked for another one right away (an animation)
    was_animating: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    pub frames: u64,
    pub dropped: u64,
    pub fps: f32,
    pub p50_ms: f32,
    pub p99_ms: f32,
    pub max_ms: f32,
}

fn pct(v: &[f32], p: f32) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    s[((s.len() - 1) as f32 * p).round() as usize]
}

impl FrameStats {
    pub fn begin(&mut self) {
        self.started = Some(Instant::now());
    }

    /// End of a frame; `budget_ms` is the refresh interval (16.7 at 60 Hz),
    /// `animating`: another frame is wanted right away.
    pub fn end(&mut self, budget_ms: f32, animating: bool) {
        let Some(s) = self.started.take() else { return };
        let now = Instant::now();
        let render = s.elapsed().as_secs_f32() * 1000.0;
        push(&mut self.render_ms, render);
        // a frame that took longer than a refresh missed at least one vblank
        let slow_render = (render / budget_ms) as u64;
        self.dropped += slow_render;
        if slow_render > 0 && std::env::var_os("WAYHOE_FRAMELOG").is_some() {
            tracing::info!("slow frame: {render:.1} ms to render");
        }
        if let Some(last) = self.last_end {
            let iv = now.duration_since(last).as_secs_f32() * 1000.0;
            // only frames of a running animation say anything about drops
            // longer gaps mean the animation had already ended (idle), not jank
            if self.was_animating && iv < budget_ms * 6.0 {
                push(&mut self.interval_ms, iv);
                if iv > budget_ms * 1.5 && std::env::var_os("WAYHOE_FRAMELOG").is_some() {
                    tracing::info!("slow frame: {iv:.1} ms since the last, {:.1} ms to render", s.elapsed().as_secs_f32() * 1000.0);
                }
                if iv > budget_ms * 1.5 {
                    self.dropped += ((iv / budget_ms).round() as u64).saturating_sub(1).saturating_sub(slow_render);
                }
            }
        }
        self.last_end = Some(now);
        self.was_animating = animating;
        self.frames += 1;
    }

    pub fn summary(&self) -> Summary {
        let r: Vec<f32> = self.render_ms.iter().copied().collect();
        let iv: Vec<f32> = self.interval_ms.iter().rev().take(60).copied().collect();
        let mean_iv = if iv.is_empty() { 0.0 } else { iv.iter().sum::<f32>() / iv.len() as f32 };
        Summary {
            frames: self.frames,
            dropped: self.dropped,
            fps: if mean_iv > 0.0 { 1000.0 / mean_iv } else { 0.0 },
            p50_ms: pct(&r, 0.5),
            p99_ms: pct(&r, 0.99),
            max_ms: r.iter().copied().fold(0.0, f32::max),
        }
    }

    pub fn hud_text(&self) -> String {
        let s = self.summary();
        format!("{:.0} fps   {:.1} ms   p99 {:.1} ms   {} dropped", s.fps, s.p50_ms, s.p99_ms, s.dropped)
    }

    pub fn json(&self) -> String {
        let s = self.summary();
        format!(
            "{{\"frames\": {}, \"dropped\": {}, \"fps\": {:.1}, \"p50_ms\": {:.2}, \"p99_ms\": {:.2}, \"max_ms\": {:.2}}}",
            s.frames, s.dropped, s.fps, s.p50_ms, s.p99_ms, s.max_ms
        )
    }
}

fn push(q: &mut VecDeque<f32>, v: f32) {
    if q.len() == KEEP {
        q.pop_front();
    }
    q.push_back(v);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_and_drops() {
        let mut f = FrameStats::default();
        for v in 1..=100 {
            push(&mut f.render_ms, v as f32);
        }
        let s = f.summary();
        assert_eq!(s.p50_ms, 51.0);
        assert_eq!(s.p99_ms, 99.0);
        assert_eq!(s.max_ms, 100.0);
        // a 50 ms gap at 60 Hz = 2 missed refreshes
        f.begin();
        f.end(16.7, true);
        f.last_end = Some(Instant::now() - std::time::Duration::from_millis(50));
        f.begin();
        f.end(16.7, false);
        assert_eq!(f.dropped, 2);
        // an idle gap after a still frame is not a drop
        f.last_end = Some(Instant::now() - std::time::Duration::from_millis(500));
        f.begin();
        f.end(16.7, true);
        assert_eq!(f.dropped, 2);
        // ...nor is the gap after an animation's last frame
        f.last_end = Some(Instant::now() - std::time::Duration::from_millis(400));
        f.begin();
        f.end(16.7, false);
        assert_eq!(f.dropped, 2);
    }
}
