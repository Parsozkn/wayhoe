//! Screen recording (Shift+Super+6, `wayhoe msg record`): frames of the
//! primary output go to ffmpeg (H.264 .mp4 on the Desktop) at 30 fps. A writer
//! thread with a two-frame queue keeps a slow encoder from stalling the
//! compositor; frames are dropped then and the last one repeated to keep time.
use smithay::{
    backend::renderer::gles::GlesRenderer,
    output::Output,
    utils::{Physical, Size},
};
use std::{
    io::Write,
    process::{Child, Stdio},
    sync::{mpsc, Arc},
    time::Instant,
};

use crate::{render::WayhoeElement, Wayhoe};

const FPS: f64 = 30.0;

pub struct Recorder {
    child: Child,
    tx: Option<mpsc::SyncSender<Arc<Vec<u8>>>>,
    pub started: Instant,
    written: u64,
    size: Size<i32, Physical>,
    output: Output,
    pub path: std::path::PathBuf,
}

/// How many frames should exist after `secs` seconds minus those written (capped).
pub fn frames_due(secs: f64, written: u64) -> u64 {
    ((secs * FPS) as u64 + 1).saturating_sub(written).min(FPS as u64)
}

impl Wayhoe {
    pub fn toggle_recording(&mut self) {
        if let Some(mut rec) = self.recorder.take() {
            drop(rec.tx.take());
            let path = rec.path.clone();
            // ffmpeg finishes the file once its input closes
            std::thread::spawn(move || {
                let _ = rec.child.wait();
            });
            self.handle_ipc(&format!("notify Screen recording saved to {}", path.display()));
            return;
        }
        let Some(output) = self.output() else { return };
        let size = output.current_mode().map(|m| m.size).unwrap_or_default();
        let path = crate::screenshot::desktop_dir().join(format!("Screen Recording {}.mp4", chrono::Local::now().format("%Y-%m-%d at %H.%M.%S")));
        if std::env::var_os("WAYHOE_DRY_RUN").is_some() {
            tracing::info!("dry run: record to {}", path.display());
            return;
        }
        let child = std::process::Command::new("ffmpeg")
            .args(["-loglevel", "error", "-f", "rawvideo", "-pixel_format", "rgba", "-video_size", &format!("{}x{}", size.w, size.h), "-framerate", "30", "-i", "-"])
            .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "23", "-pix_fmt", "yuv420p", "-movflags", "+faststart"])
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                self.handle_ipc(&format!("notify Screen recording needs ffmpeg ({e})"));
                return;
            }
        };
        let Some(mut stdin) = child.stdin.take() else { return };
        let (tx, rx) = mpsc::sync_channel::<Arc<Vec<u8>>>(2);
        std::thread::spawn(move || {
            for f in rx {
                if stdin.write_all(&f).is_err() {
                    break;
                }
            }
        });
        self.recorder = Some(Recorder { child, tx: Some(tx), started: Instant::now(), written: 0, size, output, path });
        self.wake();
    }

    /// Called after every frame with its elements.
    pub fn record_frame(&mut self, r: &mut GlesRenderer, elements: &[WayhoeElement], output: &Output) {
        let Some(rec) = self.recorder.as_mut() else { return };
        if &rec.output != output {
            return;
        }
        let due = frames_due(rec.started.elapsed().as_secs_f64(), rec.written);
        if due == 0 {
            return;
        }
        let refs: Vec<&WayhoeElement> = elements.iter().collect();
        let Ok(rgba) = crate::screenshot::render_refs(r, &refs, rec.size) else { return };
        let frame = Arc::new(rgba);
        for _ in 0..due {
            // a full queue means the encoder is behind: skip rather than block
            if let Some(tx) = &rec.tx {
                let _ = tx.try_send(frame.clone());
            }
            rec.written += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn frames_keep_wall_clock_time() {
        assert_eq!(super::frames_due(0.0, 0), 1);
        assert_eq!(super::frames_due(0.0, 1), 0);
        // half a second idle: the next frame stands in for the missing 15
        assert_eq!(super::frames_due(0.5, 1), 15);
        assert_eq!(super::frames_due(10.0, 1), 30);
    }
}
