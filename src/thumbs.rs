//! Vorschaubilder: werden erst geladen, wenn eine Kachel zu sehen ist, und danach vom Speicher
//! genommen. Nur von YouTubes Bildserver, der Dateiname ist die gepruefte Video-ID.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const WORKERS: usize = 4;
const MAX_QUEUE: usize = 40;
const MAX_BYTES: u64 = 2 * 1024 * 1024;
const KEEP: Duration = Duration::from_secs(30 * 86_400);

#[derive(Default)]
struct Queue {
    /// zuletzt angefragte zuerst (die sind gerade zu sehen)
    wanted: Vec<String>,
    active: HashSet<String>,
    failed: HashMap<String, Instant>,
}

#[derive(Clone)]
pub struct Thumbs {
    dir: PathBuf,
    queue: Arc<(Mutex<Queue>, Condvar)>,
}

impl Thumbs {
    /// `ready` wird nach jedem neuen Bild aufgerufen (aus einem anderen Thread)
    pub fn new(dir: PathBuf, ready: impl Fn() + Send + Clone + 'static) -> Thumbs {
        let _ = std::fs::create_dir_all(&dir);
        let t = Thumbs { dir, queue: Default::default() };
        for i in 0..WORKERS {
            let (t, ready) = (t.clone(), ready.clone());
            std::thread::spawn(move || {
                if i == 0 {
                    t.prune();
                }
                t.work(&ready)
            });
        }
        t
    }

    /// Bilddatei, falls schon da; sonst wird sie geholt
    pub fn get(&self, id: &str) -> Option<PathBuf> {
        if id.len() != 11 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return None;
        }
        let path = self.path(id);
        if path.exists() {
            return Some(path);
        }
        let (lock, cond) = &*self.queue;
        let mut q = lock.lock().unwrap();
        let blocked = q.failed.get(id).is_some_and(|t| t.elapsed() < Duration::from_secs(60));
        if !blocked && !q.active.contains(id) {
            q.wanted.retain(|w| w != id);
            q.wanted.push(id.to_string());
            if q.wanted.len() > MAX_QUEUE {
                q.wanted.remove(0);
            }
            cond.notify_one();
        }
        None
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jpg"))
    }

    fn work(&self, ready: &impl Fn()) {
        let (lock, cond) = &*self.queue;
        loop {
            let id = {
                let mut q = lock.lock().unwrap();
                loop {
                    if let Some(id) = q.wanted.pop() {
                        q.active.insert(id.clone());
                        break id;
                    }
                    q = cond.wait(q).unwrap();
                }
            };
            let ok = fetch(&id, &self.path(&id));
            let mut q = lock.lock().unwrap();
            q.active.remove(&id);
            if !ok {
                q.failed.insert(id, Instant::now());
            }
            drop(q);
            if ok {
                ready();
            }
        }
    }

    fn prune(&self) {
        for f in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let age = f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            if age.is_some_and(|a| a > KEEP) {
                let _ = std::fs::remove_file(f.path());
            }
        }
    }
}

fn fetch(id: &str, path: &Path) -> bool {
    // nur zum Testen am PC umlenkbar
    let base = if cfg!(target_os = "android") { None } else { std::env::var("FERRODL_THUMB_URL").ok() };
    let base = base.unwrap_or_else(|| "https://i.ytimg.com".into());
    // die grosse Fassung gibt es nicht zu jedem Video
    ["sddefault", "hqdefault"].iter().any(|size| {
        let data = ureq::get(format!("{base}/vi/{id}/{size}.jpg"))
            .config()
            .timeout_global(Some(Duration::from_secs(20)))
            .build()
            .call()
            .ok()
            .and_then(|r| r.into_body().into_with_config().limit(MAX_BYTES).read_to_vec().ok());
        let Some(data) = data.filter(|d| d.starts_with(&[0xff, 0xd8])) else { return false };
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, data).is_ok() && std::fs::rename(&tmp, path).is_ok()
    })
}
