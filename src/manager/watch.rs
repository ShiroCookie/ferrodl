//! Streamen und "weiterschauen": Liste der gestreamten Videos und die Position, bis zu der ein
//! Stream oder eine heruntergeladene Datei gesehen wurde. Der eingebaute Player meldet die Position
//! laufend, eine andere App erst beim Schliessen; die Java-Seite haengt sie an `player_results.txt`
//! an (ueberlebt ein Prozessende).
use super::history::now_secs;
use super::videos::VideoRow;
use super::{new_gid, url_name, Cmd, Manager, Row};
use crate::subs;
use super::sync::watched_record;
use crate::sync::num;
use crate::video::{ms_to_original, ms_to_played};
use crate::video::{self, Quality, SbAction, Segment, VideoInfo};
use serde_json::{json, Value};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAX_ITEMS: usize = 50;
/// Laufende Wiedergabe: neue Stelle erst nach so vielen Sekunden Unterschied in den Sync
const SYNC_STEP: f64 = 60.0;
/// Schnellstes Abspieltempo (PlayerActivity.SPEEDS)
const MAX_SPEED: f64 = 3.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Progress {
    /// Millisekunden
    pub pos: u64,
    pub duration: u64,
    pub finished: bool,
    /// zuletzt geschaut (Unix-Sekunden)
    pub at: u64,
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
    /// uebersprungene Stellen (Zeit im Original); `progress` gilt ohne sie
    cuts: Vec<(f64, f64)>,
    /// zu den Schnitten gehoerende SponsorBlock-Segmente
    segments: Vec<Segment>,
    /// Laenge im Original (Sekunden)
    length: f64,
    sponsorblock: bool,
    /// laufende Wiedergabe: Beginn (Unix-Sekunden) und Startposition (ms)
    started: u64,
    from: u64,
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
    cuts: Vec<(f64, f64)>,
    segments: Vec<Segment>,
    sponsorblock: bool,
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

/// Der eingebaute Player konnte das Video nicht starten (Dauer < 0): Gemerktes bleibt stehen
fn never_started(line: &str) -> Option<&str> {
    let mut f = line.splitn(3, '\t');
    f.nth(1)?.starts_with('-').then(|| f.next())?
}

/// Zeile aus `player_results.txt`; `true`: Schlussmeldung, sonst laeuft die Wiedergabe noch
fn parse_result(line: &str) -> Option<(Progress, &str, bool)> {
    let running = line.strip_prefix('~');
    let line = running.unwrap_or(line);
    let mut f = line.splitn(3, '\t');
    let (pos, dur) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
    Some((progress(pos, dur), f.next().filter(|k| !k.is_empty())?, running.is_none()))
}

impl Manager {
    fn watch_path(&self) -> PathBuf {
        self.settings.data_dir.join("watch.json")
    }

    /// `false`: es gab keine (lesbare) Datei
    pub(super) fn load_watch(&mut self) -> bool {
        let path = self.watch_path();
        let loaded = self.load_file(&path);
        let found = loaded.is_some();
        self.watch = loaded.unwrap_or_default();
        self.watch.files.retain(|p, _| Path::new(p).exists());
        found
    }

    pub(super) fn save_watch(&mut self) {
        self.watch.items.sort_by_key(|i| std::cmp::Reverse(i.at));
        self.watch.items.truncate(MAX_ITEMS);
        crate::files::write(&self.watch_path(), &self.watch);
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
                    (item.progress, item.cuts) = (old.progress, old.cuts);
                }
            }
            // Position auf die jetzigen Schnitte umrechnen
            let original = ms_to_original(item.progress.pos, &item.cuts);
            item.progress.pos = if item.progress.pos > 0 { ms_to_played(original, &p.cuts) } else { 0 };
            (item.cuts, item.segments, item.sponsorblock, item.length) = (p.cuts, p.segments, p.sponsorblock, p.info.duration);
            (item.started, item.from) = (now_secs(), item.progress.pos);
            let url = crate::stream::start(p.info, &item.url, item.quality, &p.keep, &item.id)?;
            launch(&url, &item.title, item.progress.pos).inspect_err(|_| {
                crate::stream::stop(&url);
            })
        });
        match started {
            Ok(()) => self.record_stream(&item, 0, 0),
            Err(e) => item.error = e,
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
        if path.is_none() && !self.sync.store.is_watched(key) {
            self.record("video", &subs::url_of(key), Value::Null);
        }
    }

    /// Statistik eines gestreamten Videos: `end` = bis hierhin geschaut (ms, abgespielte Zeit)
    fn record_stream(&mut self, i: &WatchItem, end: u64, bytes: u64) {
        let id = i.key();
        let now = now_secs();
        let old = self.sync.store.all("stream").find(|(_, e)| e.own && e.data["id"] == id.as_str()).map(|(k, e)| (k.clone(), e.data.clone()));
        let (key, mut d) = old.unwrap_or_else(|| (format!("{now}/{id}"), json!({ "created": now, "id": id, "segments": [], "watched": 0.0, "bytes": 0.0 })));
        d["timestamp"] = now.into();
        d["title"] = i.title.clone().into();
        d["url"] = subs::url_of(&id).into();
        d["duration"] = i.length.into();
        d["sponsorblock"] = (d["sponsorblock"] == true || i.sponsorblock).into();
        // der Player meldet nur die Endposition: Vorspulen darf nicht als geschaut zaehlen,
        // deshalb hoechstens die vergangene Zeit beim schnellsten Tempo
        let secs = (end.saturating_sub(i.from) as f64 / 1000.0).min(now.saturating_sub(i.started) as f64 * MAX_SPEED);
        d["watched"] = (num(&d, "watched") + secs).into();
        d["bytes"] = (num(&d, "bytes") + bytes as f64).into();
        // nur Stellen, ueber die die Wiedergabe wirklich hinweg ist; jede zaehlt einmal
        let (from, to) = (ms_to_original(i.from, &i.cuts) as f64 / 1000.0, ms_to_original(end, &i.cuts) as f64 / 1000.0);
        if let Some(list) = d["segments"].as_array_mut().filter(|_| end > i.from) {
            for s in i.segments.iter().filter(|s| s.start >= from - 0.5 && s.end <= to + 0.5) {
                if !list.iter().any(|o| o["category"] == s.category.as_str() && (num(o, "end") - s.end).abs() < 0.5) {
                    list.push(json!({ "category": s.category, "start": s.start, "end": s.end, "action": "Remove" }));
                }
            }
        }
        self.record("stream", &key, d);
    }

    /// Position (Original, ms) uebernehmen: in den Stream-Eintrag und in geladene Dateien
    fn put_position(&mut self, key: &str, pos: u64, duration: u64, at: u64) -> bool {
        let to = |cuts: &[(f64, f64)]| Progress { pos: ms_to_played(pos, cuts), duration: ms_to_played(duration, cuts), finished: false, at };
        let mut found = false;
        if let Some(i) = self.watch.items.iter_mut().find(|i| i.key() == key) {
            (i.progress, i.at, found) = (to(&i.cuts), at, true);
        }
        for j in self.jobs.iter().filter(|j| j.video_key() == key) {
            if let Some(f) = j.file().filter(|f| Path::new(f).exists()) {
                self.watch.files.insert(f, to(j.cuts()));
                found = true;
            }
        }
        found
    }

    /// Position von einem anderen Geraet
    pub(super) fn take_position(&mut self, key: &str, title: &str, pos: u64, duration: u64, at: u64) {
        if !self.put_position(key, pos, duration, at) {
            let url = subs::url_of(key);
            if !video::is_video_url(&url) {
                return;
            }
            let video = if url != key { format!("YouTube:{key}") } else { String::new() };
            let progress = Progress { pos, duration, finished: false, at };
            let (id, quality) = (format!("w{}", new_gid()), self.settings.video.quality);
            self.watch.items.push(WatchItem { id, url, quality, title: title.into(), video, progress, at, ..Default::default() });
        }
    }

    /// Auf einem anderen Geraet zu Ende gesehen oder zurueckgesetzt
    pub(super) fn drop_position(&mut self, key: &str, finished: bool) {
        self.watch.items.retain(|i| i.key() != key || i.preparing);
        for f in self.jobs.iter().filter(|j| j.video_key() == key).filter_map(|j| j.file()) {
            if let Some(p) = self.watch.files.get_mut(&f) {
                (p.pos, p.finished) = (0, finished);
            }
        }
    }

    /// Gemerkte Stellen als Sync-Eintraege (Bestand beim ersten Start)
    pub(super) fn watch_records(&self) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        for i in self.watch.items.iter().filter(|i| i.progress.pos > 0 || i.progress.finished) {
            out.push((i.key(), i.title.clone(), i.progress, i.cuts.as_slice()));
        }
        for j in &self.jobs {
            if let Some(p) = j.file().and_then(|f| self.watch.files.get(&f)).filter(|p| p.pos > 0 || p.finished) {
                out.push((j.video_key(), j.title(), *p, j.cuts()));
            }
        }
        out.into_iter().map(|(key, title, p, cuts)| (subs::url_of(&key), position_record(&key, &title, &p, cuts))).collect()
    }

    pub(super) fn watch_title(&self, key: &str) -> Option<String> {
        self.watch.items.iter().find(|i| i.key() == key).map(|i| i.title.clone()).filter(|t| !t.is_empty())
    }

    /// Startposition einer geladenen Datei, wenn das Video bisher nur gestreamt wurde
    pub(super) fn start_pos(&self, key: &str) -> u64 {
        let original = self.watch.items.iter().find(|i| i.key() == key).map_or(0, |i| ms_to_original(i.progress.pos, &i.cuts));
        let cuts = self.jobs.iter().find(|j| j.video_key() == key).map_or(&[][..], |j| j.cuts());
        ms_to_played(original, cuts)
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
        let mut places = Vec::new();
        let mut streamed = Vec::new();
        for key in text.lines().filter_map(never_started) {
            crate::stream::stop(key);
        }
        let started = text.lines().filter(|l| never_started(l).is_none());
        for (mut p, key, last) in started.filter_map(parse_result) {
            // "zu Ende" zaehlt erst, wenn der Player es am Schluss meldet
            if !last && p.finished {
                continue;
            }
            p.at = now_secs();
            let video = if key.starts_with("http://127.0.0.1:") {
                let bytes = if last { crate::stream::stop(key) } else { 0 };
                let id = key.rsplit('/').next().unwrap_or("");
                self.watch.items.iter_mut().find(|i| i.id == id).map(|i| {
                    i.progress = p;
                    i.at = p.at;
                    // am Ende meldet der Player keine Position
                    let end = if p.finished { ms_to_played((i.length * 1000.0) as u64, &i.cuts) } else { p.pos };
                    if last {
                        streamed.push((i.clone(), end, bytes));
                    }
                    (i.key(), i.title.clone(), i.cuts.clone())
                })
            } else {
                self.watch.files.insert(key.to_string(), p);
                self.jobs.iter().find(|j| j.file().as_deref() == Some(key)).map(|j| (j.video_key(), j.title(), j.cuts().to_vec()))
            };
            match video {
                Some((key, ..)) if p.finished => seen.push(key),
                Some((key, title, cuts)) => places.push((key, title, p, cuts, last)),
                None => {}
            }
        }
        for (item, end, bytes) in streamed {
            self.record_stream(&item, end, bytes);
        }
        for key in seen {
            self.drop_position(&key, true);
            self.mark_seen(&key, true);
        }
        for (key, title, p, cuts, last) in places {
            // Stream und geladene Datei desselben Videos gemeinsam weiterfuehren
            self.put_position(&key, ms_to_original(p.pos, &cuts), ms_to_original(p.duration, &cuts), p.at);
            // schon einmal zu Ende gesehen: das bleibt so
            let url = subs::url_of(&key);
            let synced = self.sync.store.get("video", &url).map_or(0.0, |d| num(d, "pos"));
            let moved = (ms_to_original(p.pos, &cuts) as f64 / 1000.0 - synced).abs();
            if !self.sync.store.is_watched(&key) && (last || moved >= SYNC_STEP) {
                let data = if p.pos > 0 { position_record(&key, &title, &p, &cuts) } else { Value::Null };
                self.record("video", &url, data);
            }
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

    /// Dauer eines gestreamten Videos im Original (Sekunden), 0 = unbekannt
    pub(super) fn watch_length(&self, key: &str) -> u64 {
        self.watch.items.iter().find(|i| i.key() == key).map_or(0, |i| i.length as u64)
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

/// Sync-Eintrag "video"; Zeiten in Sekunden im Original
fn position_record(key: &str, title: &str, p: &Progress, cuts: &[(f64, f64)]) -> Value {
    let url = subs::url_of(key);
    if p.finished {
        return watched_record(&url, title);
    }
    let secs = |ms| ms_to_original(ms, cuts) as f64 / 1000.0;
    json!({ "url": url, "title": title, "watched": false, "pos": secs(p.pos), "dur": secs(p.duration), "at": p.at })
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
    let mut segments = Vec::new();
    let sponsorblock = info.is_youtube() && !cut.is_empty();
    if info.is_youtube() {
        match video::sponsor_segments(&info.id, &cut) {
            Ok(s) => {
                remove = video::merge_ranges(s.iter().map(|s| (s.start, s.end)).collect(), info.duration);
                segments = s;
            }
            Err(e) => note = format!("ungeschnitten, {e}"),
        }
    }
    let mut keep = video::keep_ranges(&remove, info.duration);
    if keep.is_empty() {
        // alles markiert: dann lieber das ganze Video
        keep = vec![(0.0, None)];
        remove.clear();
        segments.clear();
    }
    if !remove.is_empty() {
        let secs: f64 = remove.iter().map(|(a, b)| b - a).sum();
        note = format!("{} Stelle(n) übersprungen ({})", remove.len(), clock((secs * 1000.0) as u64));
    }
    Ok(Prepared { info, keep, cuts: remove, segments, sponsorblock, note })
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
        assert_eq!(never_started("90000\t-1\t/a"), Some("/a"));
        assert_eq!(never_started("-1\t600000\t/a"), None);
        assert!(!parse_result("~90000\t600000\t/a").unwrap().2);
        let (p, key, last) = parse_result("90000\t600000\t/a/b\tc.mkv").unwrap();
        assert!(last);
        assert_eq!((p.pos, key), (90_000, "/a/b\tc.mkv"));
        assert!(parse_result("x\t1\tk").is_none());
        assert!(parse_result("1\t1\t").is_none());
        assert_eq!((clock(754_000), clock(3_725_000)), ("12:34".into(), "1:02:05".into()));
    }
}
