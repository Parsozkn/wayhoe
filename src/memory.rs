//! Remembers where each app's window was, by app id
//! (`~/.local/state/wayhoe/windows.toml`).
use smithay::utils::{Logical, Rectangle};
use std::{collections::HashMap, path::PathBuf};

fn path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"));
    base.join("wayhoe/windows.toml")
}

#[derive(Default)]
pub struct WindowMemory {
    frames: HashMap<String, [i32; 4]>,
}

impl WindowMemory {
    pub fn load() -> Self {
        let frames = std::fs::read_to_string(path()).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default();
        WindowMemory { frames }
    }

    pub fn get(&self, app: &str) -> Option<Rectangle<i32, Logical>> {
        let [x, y, w, h] = *self.frames.get(app)?;
        Some(Rectangle::new((x, y).into(), (w, h).into()))
    }

    pub fn remember(&mut self, app: &str, frame: Rectangle<i32, Logical>) {
        if app.is_empty() || frame.size.w < 80 || frame.size.h < 60 {
            return;
        }
        self.frames.insert(app.to_string(), [frame.loc.x, frame.loc.y, frame.size.w, frame.size.h]);
        let p = path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(text) = toml::to_string(&self.frames) {
            let _ = std::fs::write(p, text);
        }
    }
}
