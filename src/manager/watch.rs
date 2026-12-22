//! Streamen und "weiterschauen": Liste der gestreamten Videos und die Position, bis zu der ein
//! Stream oder eine heruntergeladene Datei gesehen wurde. Die Position meldet der Player beim
//! Schliessen; die Java-Seite haengt sie an `player_results.txt` an (ueberlebt ein Prozessende).
use super::history::now_secs;
use super::videos::VideoRow;
use super::{new_gid, url_name, Cmd, Manager, Row};
use crate::subs;
use crate::video::{self, Quality, SbAction, VideoInfo};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAX_ITEMS: usize = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Progress {
    /// Millisekunden
    pub pos: u64,
    pub duration: u64,
    pub finished: bool,
    /// zuletzt geschaut (Unix-Sekunden)
    at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct WatchItem {
    /// "w…"
    id: String,
    url: String,
    quality: Quality,
    title: String,
    /// Dienst + Video-ID: dasselbe Video ueber einen anderen Link ist derselbe Eintrag
    video: String,
    info: String,
    progress: Progress,
    at: u64,
    #[serde(skip)]
    preparing: bool,
    #[serde(skip)]
    error: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Watch {
    items: Vec<WatchItem>,
    /// heruntergeladene Dateien: Pfad -> Position
    files: BTreeMap<String, Progress>,
}

impl WatchItem {
    /// YouTube-ID, sonst die Adresse (wie in subs.rs)
    fn key(&self) -> String {
        self.video.strip_prefix("YouTube:").map_or_else(|| subs::key_of(&self.url), str::to_owned)
    }
}

/// Ergebnis des Vorbereitungs-Threads
pub struct Prepared {
    info: VideoInfo,
    keep: Vec<(f64, Option<f64>)>,
    note: String,
}

/// 754000 -> "12:34"
pub(super) fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Meldung des Players auswerten. `pos < 0`: bis zum Ende gelaufen.
fn progress(pos: i64, duration: i64) -> Progress {
    let duration = duration.max(0) as u64;
    let finished = Progress { duration, finished: true, ..Default::default() };
    let Ok(pos) = u64::try_from(pos) else { return finished };
    // Abspann nicht abwarten: die letzten 3 % (10 s bis 1 min) zaehlen als gesehen
    if duration > 0 && pos + (duration * 3 / 100).clamp(10_000, 60_000).min(duration / 4) >= duration {
        return finished;
    }
    Progress { pos: if pos < 5_000 { 0 } else { pos }, duration, ..Default::default() }
}

fn parse_result(line: &str) -> Option<(Progress, &str)> {
    let mut f = line.splitn(3, '\t');
    let (pos, dur) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
    Some((progress(pos, dur), f.next().filter(|k| !k.is_empty())?))
}

impl Manager {
    fn watch_path(&self) -> PathBuf {
        self.settings.data_dir.join("watch.json")
    }

    pub(super) fn load_watch(&mut self) {
        self.watch = std::fs::read(self.watch_path()).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
        self.watch.files.retain(|p, _| Path::new(p).exists());
    }

    fn save_watch(&mut self) {
        self.watch.items.sort_by_key(|i| std::cmp::Reverse(i.at));
        self.watch.items.truncate(MAX_ITEMS);
        if let Ok(d) = serde_json::to_vec(&self.watch) {
            let tmp = self.watch_path().with_extension("json.tmp");
            if std::fs::write(&tmp, d).is_ok() {
                let _ = std::fs::rename(&tmp, self.watch_path());
            }
        }
    }

    /// Neuen Link abspielen
    pub(super) fn play_url(&mut self, url: String, quality: Option<Quality>) -> Result<(), String> {
        if !video::is_video_url(&url) {
            return Err("Abspielen geht nur mit Video-Links (YouTube & Co.).".into());
        }
        let quality = quality.unwrap_or(self.settings.video.quality);
        let id = match self.watch.items.iter_mut().find(|i| i.key() == subs::key_of(&url)) {
            Some(i) => {
                i.quality = quality;
                i.id.clone()
            }
            None => {
                let id = format!("w{}", new_gid());
                self.watch.items.push(WatchItem { id: id.clone(), url, quality, ..Default::default() });
                id
            }
        };
        self.play_item(&id)
    }

    fn play_item(&mut self, id: &str) -> Result<(), String> {
        let Some(i) = self.watch.items.iter_mut().find(|i| i.id == id) else { return Ok(()) };
        if i.preparing {
            return Ok(());
        }
        i.preparing = true;
        i.error.clear();
        i.at = now_secs();
        let (id, url, quality) = (i.id.clone(), i.url.clone(), i.quality);
        self.save_watch();
        let (settings, tx) = (self.settings.video.clone(), self.tx.clone());
        std::thread::spawn(move || {
            let result = prepare(&url, quality, &settings);
            let _ = tx.send(Cmd::PlayReady { id, result });
        });
        Ok(())
    }

    pub(super) fn play_ready(&mut self, id: String, result: Result<Prepared, String>) {
        let Some(mut item) = self.watch.items.iter().position(|i| i.id == id).map(|n| self.watch.items.remove(n)) else {
            return; // inzwischen entfernt
        };
        item.preparing = false;
        let started = result.and_then(|p| {
            item.title = p.info.title.clone();
            item.video = format!("{}:{}", p.info.service, p.info.id);
            item.info = format!("{} · {}", p.info.service, p.info.summary());
            if !p.note.is_empty() {
                item.info.push_str(&format!(" · {}", p.note));
            }
            // dasselbe Video schon einmal ueber einen anderen Link gesehen: dort weitermachen
            if let Some(n) = self.watch.items.iter().position(|o| o.video == item.video) {
                let old = self.watch.items.remove(n);
                if item.progress == Progress::default() {
                    item.progress = old.progress;
                }
            }
            let url = crate::stream::start(p.info, &item.url, item.quality, &p.keep, &item.id)?;
            launch(&url, &item.title, item.progress.pos).inspect_err(|_| crate::stream::stop(&url))
        });
        if let Err(e) = started {
            item.error = e;
        }
        self.watch.items.push(item);
        self.save_watch();
    }

    /// Position zu einem Video vergessen ("Weiterschauen" aufraeumen)
    pub(super) fn watch_forget(&mut self, key: &str) {
        self.watch.items.retain(|i| i.key() != key);
        let path = key.strip_prefix("file:");
        let files: Vec<String> = self.jobs.iter().filter(|j| j.video_key() == key).filter_map(|j| j.file()).collect();
        self.watch.files.retain(|p, _| Some(p.as_str()) != path && !files.contains(p));
        self.save_watch();
    }

    pub(super) fn watch_title(&self, key: &str) -> Option<String> {
        self.watch.items.iter().find(|i| i.key() == key).map(|i| i.title.clone()).filter(|t| !t.is_empty())
    }

    pub(super) fn watch_pos(&self, key: &str) -> u64 {
        self.watch.items.iter().find(|i| i.key() == key).map_or(0, |i| i.progress.pos)
    }

    pub(super) fn file_progress(&self, path: &str) -> Option<Progress> {
        self.watch.files.get(path).copied()
    }

    /// Rueckmeldungen des Players einsammeln
    pub(super) fn poll_player(&mut self) {
        let path = self.settings.data_dir.join("player_results.txt");
        if !path.exists() {
            return;
        }
        // erst wegnehmen, dann lesen: eine neue Meldung landet in einer neuen Datei
        let tmp = path.with_extension("tmp");
        if std::fs::rename(&path, &tmp).is_err() {
            return;
        }
        let text = std::fs::read_to_string(&tmp).unwrap_or_default();
        let _ = std::fs::remove_file(&tmp);
        let mut seen = Vec::new();
        for (mut p, key) in text.lines().filter_map(parse_result) {
            p.at = now_secs();
            if key.starts_with("http://127.0.0.1:") {
                crate::stream::stop(key);
                let id = key.rsplit('/').next().unwrap_or("");
                if let Some(i) = self.watch.items.iter_mut().find(|i| i.id == id) {
                    i.progress = p;
                    i.at = p.at;
                    seen.extend(p.finished.then(|| i.key()));
                }
            } else {
                if p.finished {
                    seen.extend(self.jobs.iter().find(|j| j.file().as_deref() == Some(key)).map(|j| j.video_key()));
                }
                self.watch.files.insert(key.to_string(), p);
            }
        }
        for key in seen {
            self.mark_seen(&key, true);
        }
        self.save_watch();
    }

    pub(super) fn watch_preparing(&self) -> usize {
        self.watch.items.iter().filter(|i| i.preparing).count()
    }

    /// Angefangene Videos (Streams und Dateien), zuletzt geschaute zuerst
    pub(super) fn watch_started(&self) -> Vec<VideoRow> {
        let mut out: Vec<(u64, VideoRow)> = Vec::new();
        for i in self.watch.items.iter().filter(|i| !i.progress.finished) {
            let title = if i.title.is_empty() { url_name(&i.url) } else { i.title.clone() };
            out.push((i.at, VideoRow { key: i.key(), title, sub: i.info.clone(), ..Default::default() }));
        }
        for (path, p) in self.watch.files.iter().filter(|(f, p)| p.pos > 0 && Path::new(f).exists()) {
            let job = self.jobs.iter().find(|j| j.file().as_deref() == Some(path));
            let key = job.map_or_else(|| format!("file:{path}"), |j| j.video_key());
            if out.iter().any(|(_, r)| r.key == key) {
                continue;
            }
            let title = job.map(|j| j.title()).or_else(|| Some(Path::new(path).file_name()?.to_string_lossy().into_owned()));
            out.push((p.at, VideoRow { key, title: title.unwrap_or_default(), sub: "Datei".into(), ..Default::default() }));
        }
        out.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        out.into_iter().map(|(_, r)| r).collect()
    }

    /// Stand der Wiedergabe auf einer Kachel
    pub(super) fn decorate_watch(&self, r: &mut VideoRow) {
        if let Some(p) = r.key.strip_prefix("file:").and_then(|f| self.watch.files.get(f)) {
            p.show(r);
        }
        let Some(i) = self.watch.items.iter().find(|i| i.key() == r.key) else { return };
        if r.progress < 0.0 {
            i.progress.show(r);
        }
        if i.preparing {
            r.note = "Stream wird vorbereitet…".into();
        }
        r.error = i.error.clone();
    }

    /// Gemerkte Position auf den Karten fertiger Dateien
    pub(super) fn add_resume(&self, rows: &mut [Row]) {
        for r in rows.iter_mut().filter(|r| !r.path.is_empty()) {
            if let Some(p) = self.watch.files.get(&r.path) {
                r.resume_ms = p.pos;
                if p.finished {
                    r.state_text.push_str(" · zu Ende gesehen");
                } else if p.pos > 0 {
                    r.state_text.push_str(&format!(" · weiter bei {}", clock(p.pos)));
                }
            }
        }
    }
}

fn prepare(url: &str, quality: Quality, settings: &video::VideoSettings) -> Result<Prepared, String> {
    let info = video::extract(url, quality).map_err(|e| match e {
        video::ExtractError::Unsupported => "Dieser Link ist kein Video.".to_string(),
        video::ExtractError::Failed(m) => format!("Video konnte nicht aufgelöst werden: {m}"),
    })?;
    // Abfragen, was geschnitten wird; Markierungen (Kapitel) gibt es beim Streamen nicht
    let cut: Vec<&str> = settings.sb_wanted().into_iter().filter(|c| settings.sb_action(c) == SbAction::Remove).collect();
    let mut note = String::new();
    let mut remove = Vec::new();
    if info.is_youtube() {
        match video::sponsor_segments(&info.id, &cut) {
            Ok(s) => remove = video::merge_ranges(s.iter().map(|s| (s.start, s.end)).collect(), info.duration),
            Err(e) => note = format!("ungeschnitten, {e}"),
        }
    }
    let mut keep = video::keep_ranges(&remove, info.duration);
    if keep.is_empty() {
        // alles markiert: dann lieber das ganze Video
        keep = vec![(0.0, None)];
        remove.clear();
    }
    if !remove.is_empty() {
        let secs: f64 = remove.iter().map(|(a, b)| b - a).sum();
        note = format!("{} Stelle(n) übersprungen ({})", remove.len(), clock((secs * 1000.0) as u64));
    }
    Ok(Prepared { info, keep, note })
}

#[cfg(target_os = "android")]
fn launch(url: &str, title: &str, pos: u64) -> Result<(), String> {
    crate::android_share::play_stream(url, title, pos)
}

/// Desktop (Tests): mpv nicht starten, nur die Adresse ausgeben
#[cfg(not(target_os = "android"))]
fn launch(url: &str, title: &str, pos: u64) -> Result<(), String> {
    crate::log_msg(&format!("Abspielen ab {pos} ms: {url} ({title})"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_results() {
        let min = 60_000;
        // mitten drin, ganz am Anfang, im Abspann, Ende ohne Position
        assert_eq!(progress(12 * min, 20 * min).pos, 12 * 60_000);
        assert_eq!(progress(3000, 20 * min), Progress { duration: 1_200_000, ..Default::default() });
        assert!(progress(20 * min - 30_000, 20 * min).finished);
        assert!(!progress(20 * min - 40_000, 20 * min).finished);
        assert!(progress(-1, 0).finished);
        // kurzes Video, Laenge unbekannt
        assert!(!progress(10_000, 15_000).finished);
        assert_eq!(progress(9000, 0).pos, 9000);
        let (p, key) = parse_result("90000\t600000\t/a/b\tc.mkv").unwrap();
        assert_eq!((p.pos, key), (90_000, "/a/b\tc.mkv"));
        assert!(parse_result("x\t1\tk").is_none());
        assert!(parse_result("1\t1\t").is_none());
        assert_eq!((clock(754_000), clock(3_725_000)), ("12:34".into(), "1:02:05".into()));
    }
}
