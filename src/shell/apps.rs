//! .desktop entries and icon-theme lookup.
use super::draw::tiny_skia::Pixmap;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct App {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub exec: String,
    pub wm_class: String,
}

impl App {
    /// Does a window with this app_id belong to this app?
    pub fn matches(&self, app_id: &str) -> bool {
        let a = app_id.to_lowercase();
        !a.is_empty()
            && (a == self.id.to_lowercase()
                || a == self.wm_class.to_lowercase()
                || self.id.to_lowercase().rsplit('.').next() == Some(a.as_str())
                || a.rsplit('.').next() == Some(self.id.to_lowercase().as_str())
                || a == self
                    .exec
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .rsplit('/')
                    .next()
                    .unwrap_or(""))
    }

    pub fn launch(&self) {
        spawn(&self.exec);
    }
}

/// Our own helper binaries: next to the compositor when not installed.
pub fn own_binary(name: &str) -> String {
    std::env::current_exe()
        .ok()
        .map(|e| e.with_file_name(name))
        .filter(|p| p.exists())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| name.to_string())
}

/// Dark appearance for apps we launch (GTK3 ignores the portal's color-scheme).
pub static DARK_APPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn spawn(cmd: &str) {
    if cmd.trim().is_empty() {
        return;
    }
    // via sh so Exec lines with quoting and env assignments work
    let mut c = std::process::Command::new("sh");
    c.arg("-c").arg(cmd);
    if DARK_APPS.load(std::sync::atomic::Ordering::Relaxed) && std::env::var_os("GTK_THEME").is_none() {
        c.env("GTK_THEME", "Adwaita:dark");
    }
    match c.spawn() {
        Ok(_) => tracing::info!("spawned {cmd}"),
        Err(err) => tracing::warn!("failed to spawn {cmd}: {err}"),
    }
}

fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs = vec![std::env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| Path::new(&home).join(".local/share"))];
    let sys =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    dirs.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    dirs.push("/var/lib/flatpak/exports/share".into());
    dirs.push(Path::new(&home).join(".local/share/flatpak/exports/share"));
    dirs
}

fn parse_desktop(id: &str, text: &str) -> Option<App> {
    let mut in_entry = false;
    let (mut name, mut icon, mut exec, mut wm) = (None, String::new(), None, String::new());
    let mut hidden = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "Name" => name = Some(v.trim().to_string()),
            "Icon" => icon = v.trim().to_string(),
            "Exec" => exec = Some(v.trim().to_string()),
            "StartupWMClass" => wm = v.trim().to_string(),
            "NoDisplay" | "Hidden" if v.trim() == "true" => hidden = true,
            "Type" if v.trim() != "Application" => return None,
            _ => {}
        }
    }
    let exec = exec?
        .split_whitespace()
        .filter(|t| !(t.starts_with('%') && t.len() == 2))
        .collect::<Vec<_>>()
        .join(" ");
    (!hidden || id == "systemsettings").then(|| App {
        id: id.to_string(),
        name: name.unwrap_or_else(|| id.to_string()),
        icon,
        exec,
        wm_class: wm,
    })
}

pub fn load_apps() -> HashMap<String, App> {
    let mut apps = HashMap::new();
    // later dirs have lower priority: insert only if missing
    for dir in data_dirs() {
        let Ok(rd) = std::fs::read_dir(dir.join("applications")) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("desktop") {
                continue;
            }
            let id = p.file_stem().unwrap().to_string_lossy().to_string();
            if apps.contains_key(&id) {
                continue;
            }
            if let Some(app) = std::fs::read_to_string(&p)
                .ok()
                .and_then(|t| parse_desktop(&id, &t))
            {
                apps.insert(id, app);
            }
        }
    }
    apps
}

/// Icon lookup by name over the theme's directory list (no full scan).
pub struct IconTheme {
    /// (score, directory), best first
    dirs: Vec<(u32, PathBuf)>,
    pixmaps: Vec<PathBuf>,
    found: std::cell::RefCell<HashMap<String, Option<PathBuf>>>,
}

/// Size of an icon theme subdirectory ("apps/48", "48x48/apps", "scalable/apps").
fn dir_size(sub: &str) -> u32 {
    if sub.contains("scalable") {
        return 512;
    }
    sub.split('/').filter_map(|c| c.split('x').next()?.parse::<u32>().ok()).next().unwrap_or(32)
}

impl IconTheme {
    /// Reads `<theme>` and its fallbacks' index.theme; score prefers SVG then bigger sizes.
    pub fn new(theme: &str) -> Self {
        let themes = [theme, "hicolor", "breeze", "Adwaita"];
        let home = std::env::var("HOME").unwrap_or_default();
        let mut dirs = vec![];
        for (rank, t) in themes.iter().enumerate() {
            let bases = data_dirs().into_iter().map(|d| d.join("icons").join(t)).chain([PathBuf::from(format!("{home}/.icons/{t}"))]);
            for base in bases {
                let Ok(index) = std::fs::read_to_string(base.join("index.theme")) else { continue };
                let list = index.lines().find(|l| l.starts_with("Directories=")).map(|l| l["Directories=".len()..].to_string()).unwrap_or_default();
                for sub in list.split(',').map(str::trim).filter(|s| !s.is_empty() && !s.contains("symbolic") && !s.contains("@2x")) {
                    let size = dir_size(sub);
                    let score = (10 - rank as u32) * 10_000 + if size == 512 { 5_000 } else { 0 } + size.min(512);
                    dirs.push((score, base.join(sub)));
                }
            }
        }
        dirs.sort_by(|a, b| b.0.cmp(&a.0));
        // only directories that exist (themes list more than they ship)
        dirs.retain(|(_, d)| d.is_dir());
        let pixmaps = data_dirs().into_iter().map(|d| d.join("pixmaps")).filter(|d| d.is_dir()).collect();
        tracing::info!("icon theme {theme}: {} directories", dirs.len());
        IconTheme { dirs, pixmaps, found: Default::default() }
    }

    pub fn lookup(&self, name: &str) -> Option<PathBuf> {
        if name.starts_with('/') {
            return Some(PathBuf::from(name));
        }
        if let Some(p) = self.found.borrow().get(name) {
            return p.clone();
        }
        let hit = self
            .dirs
            .iter()
            .flat_map(|(_, d)| ["svg", "png"].map(|e| d.join(format!("{name}.{e}"))))
            .chain(self.pixmaps.iter().flat_map(|d| ["png", "svg", "xpm"].map(|e| d.join(format!("{name}.{e}")))))
            .find(|p| p.is_file());
        self.found.borrow_mut().insert(name.to_string(), hit.clone());
        hit
    }

    pub fn load(&self, names: &[&str], size: u32) -> Option<Pixmap> {
        names.iter().filter(|n| !n.is_empty()).find_map(|n| render_icon(&self.lookup(n)?, size))
    }
}

/// Theme icon names for a file, best first.
pub fn file_icon_names(p: &Path) -> Vec<&'static str> {
    if p.is_dir() {
        return vec!["folder"];
    }
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let v: &[&'static str] = match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "tif" | "tiff" => &["image-x-generic"],
        "mp4" | "mkv" | "webm" | "mov" | "avi" => &["video-x-generic"],
        "mp3" | "flac" | "ogg" | "wav" | "opus" | "m4a" => &["audio-x-generic"],
        "pdf" => &["application-pdf", "x-office-document"],
        "zip" | "tar" | "gz" | "xz" | "zst" | "7z" | "rar" => &["package-x-generic", "application-x-archive"],
        "doc" | "docx" | "odt" => &["x-office-document"],
        "xls" | "xlsx" | "ods" => &["x-office-spreadsheet"],
        "ppt" | "pptx" | "odp" => &["x-office-presentation"],
        "rs" | "py" | "js" | "ts" | "c" | "h" | "cpp" | "go" | "sh" | "toml" | "json" | "html" | "css" => &["text-x-script", "text-x-generic"],
        _ => &["text-x-generic"],
    };
    v.iter().copied().chain(["unknown"]).collect()
}

pub fn render_icon(path: &Path, size: u32) -> Option<Pixmap> {
    let data = std::fs::read(path).ok()?;
    if path.extension().and_then(|s| s.to_str()) == Some("svg") {
        let opt = resvg::usvg::Options::default();
        let tree = resvg::usvg::Tree::from_data(&data, &opt).ok()?;
        let mut pix = Pixmap::new(size, size)?;
        let ts = tree.size();
        let s = size as f32 / ts.width().max(ts.height());
        let dx = (size as f32 - ts.width() * s) / 2.0;
        let dy = (size as f32 - ts.height() * s) / 2.0;
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_row(s, 0.0, 0.0, s, dx, dy),
            &mut pix.as_mut(),
        );
        Some(pix)
    } else {
        let img = image::load_from_memory(&data).ok()?.to_rgba8();
        let img = image::imageops::resize(&img, size, size, image::imageops::FilterType::Lanczos3);
        pixmap_from_rgba(img.as_raw(), size, size)
    }
}

/// Straight RGBA → premultiplied Pixmap.
pub fn pixmap_from_rgba(rgba: &[u8], w: u32, h: u32) -> Option<Pixmap> {
    let mut pix = Pixmap::new(w, h)?;
    for (d, s) in pix.data_mut().chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
        let a = s[3] as u32;
        d[0] = (s[0] as u32 * a / 255) as u8;
        d[1] = (s[1] as u32 * a / 255) as u8;
        d[2] = (s[2] as u32 * a / 255) as u8;
        d[3] = s[3];
    }
    Some(pix)
}

#[cfg(test)]
mod tests {
    #[test]
    fn desktop_parsing() {
        let t = "[Desktop Entry]\nType=Application\nName=Fire\nExec=firefox %u\nIcon=firefox\n[Desktop Action new]\nName=New\nExec=x";
        let a = super::parse_desktop("firefox", t).unwrap();
        assert_eq!(a.exec, "firefox");
        assert_eq!(a.name, "Fire");
        assert!(a.matches("firefox"));
        assert!(a.matches("Firefox"));
        assert!(!a.matches("konsole"));
    }
}
