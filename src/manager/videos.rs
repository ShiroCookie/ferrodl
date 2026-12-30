//! Tab "Videos": Weiterschauen, Spaeter ansehen und Abos (Daten in subs.rs).
use super::history::now_secs;
use super::jobs::{JobState, VideoJob};
use super::watch::clock;
use super::{AddOpts, Cmd, Manager};
use crate::subs::{self, Later, Store, Video};
use crate::video::Channel;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const REFRESH_EVERY: u64 = 30 * 60;
const REFRESH_THREADS: usize = 6;
/// So viele Kacheln werden hoechstens angezeigt
const MAX_SHOWN: usize = 400;
const HOME_NEW: usize = 12;

pub enum VideoCmd {
    /// Kanal-Link, "@name" oder Kanal-ID; alles andere wird gesucht
    Subscribe(String),
    Import(String),
    Unsubscribe(String),
    Refresh,
    /// Suche, Kanal ("" = alle)
    Filter(String, String),
    HideSeen(bool),
    /// Abo-Liste angesehen: "neu" zuruecksetzen
    Visited,
    AllSeen,
    Play(String),
    Load(String),
    ToggleLater(String),
    ToggleSeen(String),
    /// aus "Weiterschauen" nehmen
    Forget(String),
    /// Treffer der Kanalsuche schliessen
    CloseHits,
    // Ergebnisse der Hintergrund-Threads
    /// Suchwort, Treffer
    Found(String, Result<Vec<Channel>, String>),
    Resolved(Result<String, String>),
    Fetched(String, Result<subs::Fetched, String>),
    LaterInfo(String, crate::video::VideoInfo),
}

/// Eine Kachel; `header` gesetzt = Ueberschrift
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoRow {
    pub header: String,
    pub key: String,
    pub title: String,
    pub sub: String,
    /// Zustand ("Weiter bei 12:34", "Lädt 40 %")
    pub note: String,
    pub error: String,
    /// 0..1, negativ = kein Balken
    pub progress: f32,
    /// Dauer ("12:34"), leer = unbekannt
    pub length: String,
    pub is_new: bool,
    pub seen: bool,
    pub later: bool,
    /// laedt oder geladen
    pub loaded: bool,
    /// laesst sich aus "Weiterschauen" entfernen
    pub started: bool,
    /// aus einem Abo
    pub from_sub: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChannelRow {
    pub id: String,
    pub name: String,
    pub info: String,
    pub error: bool,
}

/// Treffer der Kanalsuche
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HitRow {
    pub id: String,
    pub name: String,
    pub info: String,
    pub subscribed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideosView {
    pub home: Vec<VideoRow>,
    pub feed: Vec<VideoRow>,
    pub channels: Vec<ChannelRow>,
    pub hits: Vec<HitRow>,
    pub hits_query: String,
    pub new_count: usize,
    pub status: String,
    pub hide_seen: bool,
    pub channel_filter: String,
}

#[derive(Default)]
pub(super) struct Videos {
    pub(super) store: Store,
    search: String,
    channel: String,
    /// Kanaele, deren Feed noch aussteht
    pending: usize,
    total: usize,
    resolving: usize,
    /// zuletzt gesuchter Kanalname und seine Treffer
    query: String,
    hits: Vec<Channel>,
    /// Kanaele, die der naechste Durchlauf abruft
    queue: Vec<String>,
    sent: VideosView,
}

fn length_text(secs: u64) -> String {
    if secs > 0 { clock(secs * 1000) } else { String::new() }
}

type Jobs<'a> = HashMap<String, &'a VideoJob>;

fn header(t: &str) -> VideoRow {
    VideoRow { header: t.into(), ..Default::default() }
}

impl Manager {
    fn subs_path(&self) -> PathBuf {
        self.settings.data_dir.join("subs.json")
    }

    pub(super) fn save_subs(&self) {
        crate::files::write(&self.subs_path(), &self.videos.store);
    }

    /// `false`: es gab keine (lesbare) Datei
    pub(super) fn load_subs(&mut self) -> bool {
        let path = self.subs_path();
        let loaded = self.load_file(&path);
        let found = loaded.is_some();
        self.videos.store = loaded.unwrap_or_default();
        found
    }

    /// Abos alle 30 Minuten aktualisieren (nur solange die App offen ist)
    pub(super) fn videos_tick(&mut self) {
        let due = now_secs().saturating_sub(self.videos.store.last_refresh) >= REFRESH_EVERY;
        if due && !self.background && self.net.available && self.videos.pending == 0 {
            self.refresh_subs(None);
        }
        let store = &self.videos.store;
        let known = |id: &str| store.videos.iter().filter(|v| v.channel == id && v.length > 0).map(|v| v.id.clone()).collect::<HashSet<_>>();
        let ids: Vec<_> = std::mem::take(&mut self.videos.queue).into_iter().map(|id| (known(&id), id)).collect();
        let threads = REFRESH_THREADS.min(ids.len());
        let queue = Arc::new(Mutex::new(ids));
        for _ in 0..threads {
            let (queue, tx) = (queue.clone(), self.tx.clone());
            std::thread::spawn(move || loop {
                let Some((known, id)) = queue.lock().unwrap().pop() else { return };
                let r = subs::fetch(&id, &known);
                if tx.send(Cmd::Videos(VideoCmd::Fetched(id, r))).is_err() {
                    return;
                }
            });
        }
    }

    pub(super) fn refresh_subs(&mut self, only: Option<Vec<String>>) {
        let all = only.is_none();
        let ids = only.unwrap_or_else(|| self.videos.store.channels.iter().map(|c| c.id.clone()).collect());
        if all {
            self.videos.store.last_refresh = now_secs();
        }
        if ids.is_empty() {
            return;
        }
        if self.videos.pending == 0 {
            self.videos.total = 0;
        }
        self.videos.pending += ids.len();
        self.videos.total += ids.len();
        // abgerufen wird beim naechsten Durchlauf
        self.videos.queue.extend(ids);
    }

    fn subscribe(&mut self, id: String, name: &str) {
        if self.videos.store.add_channel(&id, if name.is_empty() { &id } else { name }) {
            self.save_subs();
            self.record_sub(&id);
            self.refresh_subs(Some(vec![id]));
        } else {
            self.pending_msg = Some(format!("{} ist schon abonniert.", self.videos.store.channel_name(&id)));
        }
    }

    /// Abo in die Sync-Ablage eintragen; Link und Stichwoerter aus Hyperbolic bleiben
    fn record_sub(&mut self, id: &str) {
        let Some(c) = self.videos.store.channels.iter().find(|c| c.id == id) else { return };
        let mut data = c.record();
        if let Some(old) = self.sync.store.get("sub", id) {
            data = old.clone();
            data["name"] = c.name.clone().into();
        }
        self.record("sub", id, data);
    }

    pub(super) fn drop_channel(&mut self, id: &str) {
        self.videos.store.remove_channel(id);
        if self.videos.channel == id {
            self.videos.channel.clear();
        }
    }

    /// Kanal-Links ohne ID ("@name") nacheinander aufloesen
    fn resolve(&mut self, urls: Vec<String>) {
        self.videos.resolving += urls.len();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            for u in urls {
                let r = crate::video::channel_id(&u).map_err(|e| format!("{u}: {e}"));
                if tx.send(Cmd::Videos(VideoCmd::Resolved(r))).is_err() {
                    return;
                }
            }
        });
    }

    fn search_channel(&mut self, query: &str) {
        self.videos.hits.clear();
        self.videos.query = query.to_string();
        if query.is_empty() {
            return;
        }
        self.videos.resolving += 1;
        let (tx, query) = (self.tx.clone(), query.to_string());
        std::thread::spawn(move || {
            let r = crate::video::search_channels(&query);
            let _ = tx.send(Cmd::Videos(VideoCmd::Found(query, r)));
        });
    }

    pub(super) fn video_cmd(&mut self, cmd: VideoCmd) -> Result<(), String> {
        match cmd {
            VideoCmd::Subscribe(text) => {
                let Some(url) = subs::channel_url(&text) else {
                    if subs::is_link(&text) {
                        return Err("Das ist kein YouTube-Kanal. Beispiel: https://www.youtube.com/@name".into());
                    }
                    self.search_channel(text.trim());
                    return Ok(());
                };
                match subs::channel_id_in(&url) {
                    Some(id) => {
                        let name = self.videos.hits.iter().find(|h| h.id == id).map(|h| h.name.clone());
                        self.subscribe(id, &name.unwrap_or_default());
                    }
                    None => self.resolve(vec![url]),
                }
            }
            VideoCmd::CloseHits => {
                self.videos.query.clear();
                self.videos.hits.clear();
            }
            VideoCmd::Found(query, r) => {
                self.videos.resolving = self.videos.resolving.saturating_sub(1);
                // inzwischen anders gesucht oder geschlossen
                if query != self.videos.query {
                    return Ok(());
                }
                self.videos.hits = r.map_err(|e| format!("Kanalsuche fehlgeschlagen: {e}"))?;
                if self.videos.hits.is_empty() {
                    return Err(format!("Kein Kanal zu „{query}“ gefunden."));
                }
            }
            VideoCmd::Resolved(r) => {
                self.videos.resolving = self.videos.resolving.saturating_sub(1);
                self.subscribe(r?, "");
            }
            VideoCmd::Import(text) => {
                let list = subs::parse_csv(&text);
                if list.is_empty() {
                    return Err("In der Datei stehen keine Kanäle. Erwartet wird die CSV aus Hyperbolic oder Google Takeout.".into());
                }
                let (found, mut new, mut links) = (list.len(), Vec::new(), Vec::new());
                for (id, name) in list {
                    if id.contains("://") {
                        links.push(id);
                    } else if self.videos.store.add_channel(&id, if name.is_empty() { &id } else { &name }) {
                        self.record_sub(&id);
                        new.push(id);
                    }
                }
                self.save_subs();
                self.pending_msg = Some(format!("{found} Kanäle gefunden, {} neu abonniert.", new.len() + links.len()));
                if !new.is_empty() {
                    self.refresh_subs(Some(new));
                }
                if !links.is_empty() {
                    self.resolve(links);
                }
            }
            VideoCmd::Unsubscribe(id) => {
                self.drop_channel(&id);
                // in Hyperbolic kann der Schluessel auch der Link sein
                self.forget("sub", |k, e| k == id || e.data["channel_id"] == id.as_str());
                self.save_subs();
            }
            VideoCmd::Refresh => {
                if self.videos.pending == 0 {
                    self.refresh_subs(None);
                }
            }
            VideoCmd::Fetched(id, r) => {
                let v = &mut self.videos;
                let mut named = false;
                v.pending = v.pending.saturating_sub(1);
                let last = v.pending == 0;
                // inzwischen abbestellt?
                if let Some(c) = v.store.channels.iter_mut().find(|c| c.id == id) {
                    match r {
                        Ok(subs::Fetched { name, videos, lengths }) => {
                            c.error.clear();
                            if !name.is_empty() {
                                // nur eintragen, solange der Name noch fehlte
                                named = c.name == c.id;
                                c.name = name;
                            }
                            v.store.merge(&id, videos, now_secs());
                            v.store.set_lengths(&lengths);
                            // auf einem anderen Geraet schon gesehen?
                            for i in v.store.videos.iter_mut().filter(|i| i.channel == id && !i.seen) {
                                i.seen = self.sync.store.is_watched(&i.id);
                            }
                        }
                        Err(e) => c.error = e,
                    }
                }
                if named {
                    self.record_sub(&id);
                }
                if last {
                    self.videos.store.sort_channels();
                    self.save_subs();
                }
            }
            VideoCmd::Filter(search, channel) => {
                self.videos.search = search;
                self.videos.channel = channel;
            }
            VideoCmd::HideSeen(on) => {
                self.videos.store.hide_seen = on;
                self.save_subs();
            }
            VideoCmd::Visited => {
                self.videos.store.last_visit = now_secs();
                self.save_subs();
            }
            VideoCmd::AllSeen => {
                let ids: Vec<String> = self.feed().map(|v| v.id.clone()).collect();
                for id in ids {
                    self.note_seen(&id, true);
                }
                self.save_subs();
            }
            VideoCmd::Play(key) => {
                // Geladenes von der Platte, sonst als Stream
                // Pfade nur, wenn FerroDL die Datei selbst kennt
                let file = key.strip_prefix("file:").filter(|p| self.file_progress(p).is_some()).map(str::to_owned).or_else(|| self.file_of(&key));
                match file {
                    Some(path) => {
                        // noch nicht angefangen, aber schon gestreamt? Dann dort weiter
                        let pos = self.file_progress(&path).map(|p| p.pos).filter(|p| *p > 0).unwrap_or_else(|| self.start_pos(&key));
                        return open(&path, pos);
                    }
                    None => return self.play_url(subs::url_of(&key), None),
                }
            }
            VideoCmd::Load(key) => {
                // sonst wuerde daraus ein gewoehnlicher Download von irgendwoher
                let url = subs::url_of(&key);
                if !crate::video::is_video_url(&url) {
                    return Err("FerroDL kennt diese Video-Seite nicht. Den Link kannst du unter Downloads → „+ Neu“ laden.".into());
                }
                self.start_video(url, &AddOpts::default());
            }
            VideoCmd::ToggleLater(key) => {
                if self.videos.store.is_later(&key) {
                    self.videos.store.later.retain(|l| l.key != key);
                    self.record("later", &subs::url_of(&key), serde_json::Value::Null);
                } else {
                    let s = &self.videos.store;
                    let known = s.videos.iter().find(|v| v.id == key).map(|v| (v.title.clone(), s.channel_name(&v.channel).to_string(), v.length));
                    let known = known.or_else(|| self.watch_title(&key).map(|t| (t, String::new(), self.watch_length(&key))));
                    if known.is_none() {
                        let (tx, k, q) = (self.tx.clone(), key.clone(), self.settings.video.quality);
                        std::thread::spawn(move || {
                            if let Ok(i) = crate::video::extract(&subs::url_of(&k), q) {
                                let _ = tx.send(Cmd::Videos(VideoCmd::LaterInfo(k, i)));
                            }
                        });
                    }
                    let (title, channel, length) = known.unwrap_or_default();
                    let l = Later { key, title, channel, length };
                    self.record("later", &subs::url_of(&l.key), l.record());
                    self.videos.store.later.push(l);
                }
                self.save_subs();
            }
            VideoCmd::LaterInfo(key, i) => {
                if let Some(l) = self.videos.store.later.iter_mut().find(|l| l.key == key) {
                    (l.title, l.channel, l.length) = (i.title, i.uploader, i.duration as u64);
                    let data = l.record();
                    self.record("later", &subs::url_of(&key), data);
                    self.save_subs();
                }
            }
            VideoCmd::ToggleSeen(key) => {
                let seen = self.videos.store.videos.iter().any(|v| v.id == key && v.seen);
                if !seen {
                    self.watch_forget(&key);
                }
                self.mark_seen(&key, !seen);
            }
            VideoCmd::Forget(key) => self.watch_forget(&key),
        }
        Ok(())
    }

    /// Gesehen eintragen, ohne zu speichern
    fn note_seen(&mut self, key: &str, seen: bool) {
        let url = subs::url_of(key);
        if seen {
            let title = self.video_title(key);
            self.record("video", &url, super::sync::watched_record(&url, &title));
            if self.videos.store.is_later(key) {
                self.record("later", &url, serde_json::Value::Null);
            }
        } else {
            self.record("video", &url, serde_json::Value::Null);
        }
        self.videos.store.set_seen(key, seen);
    }

    pub(super) fn video_title(&self, key: &str) -> String {
        let s = &self.videos.store;
        let known = s.videos.iter().find(|v| v.id == key).map(|v| v.title.clone());
        known.or_else(|| self.watch_title(key)).or_else(|| s.later.iter().find(|l| l.key == key).map(|l| l.title.clone())).unwrap_or_default()
    }

    pub(super) fn mark_seen(&mut self, key: &str, seen: bool) {
        self.note_seen(key, seen);
        self.save_subs();
    }

    /// Videos ohne die ausgeblendeten
    fn visible(&self) -> impl Iterator<Item = &Video> {
        let words = self.videos.store.hidden_words();
        self.videos.store.videos.iter().filter(move |v| {
            words.get(v.channel.as_str()).is_none_or(|w| {
                let title = v.title.to_lowercase();
                !w.iter().any(|w| title.contains(w))
            })
        })
    }

    fn feed(&self) -> impl Iterator<Item = &Video> {
        let v = &self.videos;
        self.visible().filter(|i| {
            (v.channel.is_empty() || i.channel == v.channel)
                && !(v.store.hide_seen && i.seen)
                && (v.search.is_empty() || subs::matches_search(&i.title, v.store.channel_name(&i.channel), &v.search))
        })
    }

    /// Fertig geladene Datei zu einem Video, falls noch vorhanden
    fn file_of(&self, key: &str) -> Option<String> {
        self.jobs.iter().filter(|j| j.video_key() == key).filter_map(|j| j.file()).find(|p| Path::new(p).exists())
    }

    /// Zustand (geladen, angefangen, wird vorbereitet) zu einer Kachel ergaenzen
    fn decorate(&self, jobs: &Jobs, mut r: VideoRow) -> VideoRow {
        r.progress = -1.0;
        r.later = self.videos.store.is_later(&r.key);
        if let Some(j) = jobs.get(&r.key) {
            match j.state() {
                JobState::Done => {
                    if let Some(p) = j.file().filter(|p| Path::new(p).exists()) {
                        r.loaded = true;
                        r.note = "Geladen".into();
                        if let Some(p) = self.file_progress(&p) {
                            p.show(&mut r);
                        }
                    }
                }
                JobState::Failed(_) => r.note = "Download fehlgeschlagen".into(),
                _ => {
                    r.loaded = true;
                    r.note = "Wird geladen…".into();
                }
            }
        }
        self.decorate_watch(&mut r);
        if r.length.is_empty() {
            r.length = length_text(self.watch_length(&r.key));
        }
        r
    }

    fn video_row(&self, jobs: &Jobs, v: &Video, now: u64) -> VideoRow {
        self.decorate(jobs, VideoRow {
            key: v.id.clone(),
            title: v.title.clone(),
            sub: format!("{} · {}", self.videos.store.channel_name(&v.channel), subs::relative(v.published, now)),
            length: length_text(v.length),
            is_new: self.videos.store.is_new(v),
            seen: v.seen,
            from_sub: true,
            ..Default::default()
        })
    }

    /// Ansicht bauen; None, wenn sich nichts geaendert hat
    pub(super) fn videos_view(&mut self) -> Option<VideosView> {
        let now = now_secs();
        let s = &self.videos.store;
        // zu jedem Video der neueste Job (steht vorn)
        let jobs: Jobs = self.jobs.iter().rev().map(|j| (j.video_key(), j)).collect();
        let mut home = Vec::new();
        let started: Vec<VideoRow> = self
            .watch_started()
            .into_iter()
            .map(|r| match s.videos.iter().find(|v| v.id == r.key) {
                Some(v) => VideoRow { started: true, ..self.video_row(&jobs, v, now) },
                None => VideoRow { started: true, ..self.decorate(&jobs, r) },
            })
            .collect();
        let open: Vec<String> = started.iter().map(|r| r.key.clone()).collect();
        if !started.is_empty() {
            home.push(header("Weiterschauen"));
            home.extend(started);
        }
        // Angefangenes steht schon oben
        let later: Vec<&Later> = s.later.iter().filter(|l| !open.contains(&l.key)).collect();
        if !later.is_empty() {
            home.push(header("Später ansehen"));
            home.extend(later.into_iter().map(|l| match s.videos.iter().find(|v| v.id == l.key) {
                Some(v) => self.video_row(&jobs, v, now),
                None => self.decorate(&jobs, VideoRow {
                    key: l.key.clone(),
                    title: if l.title.is_empty() { subs::url_of(&l.key) } else { l.title.clone() },
                    sub: l.channel.clone(),
                    length: length_text(l.length),
                    ..Default::default()
                }),
            }));
        }
        let new: Vec<VideoRow> =
            self.visible().filter(|v| !v.seen && !s.is_later(&v.id) && !open.contains(&v.id)).take(HOME_NEW).map(|v| self.video_row(&jobs, v, now)).collect();
        if !new.is_empty() {
            home.push(header("Neu aus deinen Abos"));
            home.extend(new);
        }
        let failed = s.channels.iter().filter(|c| !c.error.is_empty()).count();
        let v = &self.videos;
        let status = if v.pending > 0 {
            format!("Abos werden aktualisiert… {}/{}", v.total - v.pending, v.total)
        } else if v.resolving > 0 {
            "Kanal wird gesucht…".into()
        } else if failed > 0 {
            format!("{failed} von {} Kanälen nicht erreichbar", s.channels.len())
        } else if s.channels.is_empty() {
            String::new()
        } else {
            format!("{} Abos · {}", s.channels.len(), subs::relative(s.last_refresh, now))
        };
        let mut unseen: HashMap<&str, usize> = HashMap::new();
        let mut new_count = 0;
        for v in self.visible() {
            if !v.seen {
                *unseen.entry(&v.channel).or_default() += 1;
            }
            new_count += s.is_new(v) as usize;
        }
        let view = VideosView {
            home,
            feed: self.feed().take(MAX_SHOWN).map(|v| self.video_row(&jobs, v, now)).collect(),
            channels: s
                .channels
                .iter()
                .map(|c| ChannelRow {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    info: if !c.error.is_empty() {
                        c.error.clone()
                    } else {
                        match unseen.get(c.id.as_str()).copied().unwrap_or(0) {
                            0 => "nichts Ungesehenes".into(),
                            n => format!("{n} ungesehen"),
                        }
                    },
                    error: !c.error.is_empty(),
                })
                .collect(),
            hits: v
                .hits
                .iter()
                .map(|h| HitRow {
                    id: h.id.clone(),
                    name: h.name.clone(),
                    info: h.about.clone(),
                    subscribed: s.channels.iter().any(|c| c.id == h.id),
                })
                .collect(),
            hits_query: v.query.clone(),
            new_count,
            status,
            hide_seen: s.hide_seen,
            channel_filter: s.channel_name(&v.channel).to_string(),
        };
        if view == self.videos.sent {
            return None;
        }
        self.videos.sent = view.clone();
        Some(view)
    }
}

impl super::watch::Progress {
    pub(super) fn show(&self, r: &mut VideoRow) {
        if self.finished {
            r.note = "Zu Ende gesehen".into();
        } else if self.pos > 0 {
            r.note = format!("Weiter bei {} von {}", clock(self.pos), clock(self.duration));
            r.progress = self.pos as f32 / self.duration.max(1) as f32;
        }
    }
}

#[cfg(target_os = "android")]
fn open(path: &str, pos: u64) -> Result<(), String> {
    crate::android_share::open_file(path, pos as i32)
}

#[cfg(not(target_os = "android"))]
fn open(path: &str, pos: u64) -> Result<(), String> {
    crate::log_msg(&format!("Datei öffnen ab {pos} ms: {path}"));
    Ok(())
}
