//! File search for Spotlight: plocate when its database is readable (fast,
//! but only as fresh as the last updatedb), otherwise a capped walk of the
//! home folder kept in memory. Only files under $HOME, never hidden ones.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

const LIMIT: usize = 5;
const WALK_CAP: usize = 60_000;

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

/// Visible path under home whose file name contains every word of `q`.
pub fn matches(path: &Path, home: &Path, q: &str) -> bool {
    let Ok(rel) = path.strip_prefix(home) else { return false };
    if rel.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
        return false;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    q.to_lowercase().split_whitespace().all(|w| name.contains(w))
}

/// Better matches first: name starts with the query, then shorter names, then shallower paths.
pub fn rank(mut v: Vec<PathBuf>, q: &str) -> Vec<PathBuf> {
    let q = q.to_lowercase();
    v.sort_by_key(|p| {
        let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        (!name.starts_with(&q), name.len(), p.components().count())
    });
    v.dedup();
    v
}

/// Does the plocate database cover the home folder at all? (Asked once.)
fn plocate_has_home() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        std::process::Command::new("plocate")
            .args(["-l", "1"])
            .arg(home().as_os_str())
            .stderr(std::process::Stdio::null())
            .output()
            .map(|o| !o.stdout.is_empty())
            .unwrap_or(false)
    })
}

fn plocate(q: &str) -> Option<Vec<PathBuf>> {
    if !plocate_has_home() {
        return None;
    }
    let home = home();
    let first = q.split_whitespace().next()?;
    let out = std::process::Command::new("plocate")
        .args(["-i", "-l", "400", "-e"])
        .arg(home.as_os_str())
        .arg(first)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() && out.stdout.is_empty() {
        return None;
    }
    let v = String::from_utf8_lossy(&out.stdout).lines().map(PathBuf::from).filter(|p| matches(p, &home, q)).collect();
    Some(v)
}

/// (built, last used, paths)
type Index = Mutex<(Instant, Instant, Arc<Vec<PathBuf>>)>;

fn index_cell() -> &'static Index {
    static INDEX: OnceLock<Index> = OnceLock::new();
    INDEX.get_or_init(|| {
        let old = Instant::now() - Duration::from_secs(3600);
        Mutex::new((old, old, Arc::new(vec![])))
    })
}

/// Frees the home index when Spotlight hasn't searched for a minute (RAM).
pub fn release_idle() {
    let mut g = index_cell().lock().unwrap();
    if !g.2.is_empty() && g.1.elapsed() > Duration::from_secs(60) {
        let old = Instant::now() - Duration::from_secs(3600);
        *g = (old, old, Arc::new(vec![]));
    }
}

/// Home folder index for systems without plocate (rebuilt after 10 min).
fn walk_index() -> Arc<Vec<PathBuf>> {
    let mut g = index_cell().lock().unwrap();
    g.1 = Instant::now();
    if g.0.elapsed() > Duration::from_secs(600) {
        let mut out = vec![];
        let mut stack = vec![(home(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                if out.len() >= WALK_CAP {
                    break;
                }
                if e.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                let p = e.path();
                if depth < 6 && e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    stack.push((p.clone(), depth + 1));
                }
                out.push(p);
            }
        }
        out.shrink_to_fit();
        *g = (Instant::now(), Instant::now(), Arc::new(out));
    }
    g.2.clone()
}

pub fn search(q: &str) -> Vec<PathBuf> {
    if q.trim().chars().count() < 2 {
        return vec![];
    }
    let found = plocate(q).unwrap_or_else(|| {
        let home = home();
        walk_index().iter().filter(|p| matches(p, &home, q)).cloned().collect()
    });
    rank(found, q).into_iter().take(LIMIT).collect()
}

/// Results for the latest query, filled in by a background thread.
#[derive(Clone, Default)]
pub struct Pending(Arc<Mutex<Option<(String, Vec<PathBuf>)>>>);

impl Pending {
    pub fn start(&self, q: String) {
        let me = self.clone();
        std::thread::spawn(move || {
            let res = search(&q);
            *me.0.lock().unwrap() = Some((q, res));
            crate::appmenu::poke();
        });
    }

    /// Results if they belong to `q`.
    pub fn take_for(&self, q: &str) -> Option<Vec<PathBuf>> {
        let mut g = self.0.lock().unwrap();
        match g.as_ref() {
            Some((pq, _)) if pq == q => g.take().map(|x| x.1),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_and_ranks() {
        let h = Path::new("/home/u");
        assert!(matches(Path::new("/home/u/Documents/Report 2025.pdf"), h, "report"));
        assert!(matches(Path::new("/home/u/Documents/Report 2025.pdf"), h, "2025 rep"));
        assert!(!matches(Path::new("/home/u/.cache/report.txt"), h, "report"));
        assert!(!matches(Path::new("/etc/report.txt"), h, "report"));
        assert!(!matches(Path::new("/home/u/reports/notes.txt"), h, "report"));
        let r = rank(vec!["/home/u/a/b/old-report.txt".into(), "/home/u/report.txt".into(), "/home/u/x/report-final.txt".into()], "report");
        assert_eq!(r[0], PathBuf::from("/home/u/report.txt"));
        assert_eq!(r[2], PathBuf::from("/home/u/a/b/old-report.txt"));
    }
}
