//! Sync mit Hyperbolic: Aenderungen von Abos, Merkliste, Gesehenem, Positionen und Statistik in
//! die Ablage (sync.rs) eintragen, abgleichen und Fremdes in FerroDLs eigene Listen uebernehmen.
use super::history::now_secs;
use super::stats::{self, StatsView};
use super::{now_ms, Cmd, Manager};
use crate::subs::{self, Later};
use crate::sync::{self, Answer, Change, Store};
use crate::video::{map_time, to_original};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Nach einer Aenderung kurz warten, ob noch mehr kommt
const SETTLE: Duration = Duration::from_secs(3);
const EVERY: Duration = Duration::from_secs(180);
const RETRY: Duration = Duration::from_secs(60);

pub enum SyncCmd {
    /// Adresse (oder Kopplungstext), Schluessel
    Connect(String, String),
    Disconnect,
    Now,
    /// Ergebnis des Abgleichs; die Zahl erkennt Ergebnisse einer frueheren Verbindung
    Done(u64, Result<Answer, String>),
    ResetStats,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyncView {
    pub server: String,
    pub status: String,
    pub error: bool,
}

#[derive(Default)]
pub(super) struct Sync {
    pub store: Store,
    changed: bool,
    stats_stale: bool,
    /// Zeitpunkt der letzten eigenen Aenderung
    touched: Option<Instant>,
    tried: Option<Instant>,
    running: bool,
    connection: u64,
    error: String,
    name: String,
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn device_name() -> String {
    #[cfg(target_os = "android")]
    let name = crate::android_share::device_model();
    #[cfg(not(target_os = "android"))]
    let name = None::<String>;
    name.filter(|n| !n.is_empty()).unwrap_or_else(|| "FerroDL".into())
}

impl Manager {
    fn sync_path(&self) -> PathBuf {
        self.settings.data_dir.join("sync.json")
    }

    /// Nach dem Laden der Listen aufrufen: beim ersten Mal kommt der Bestand in die Ablage
    pub(super) fn load_sync(&mut self) {
        self.sync.name = device_name();
        self.sync.stats_stale = true;
        if let Some(s) = Store::load(&self.sync_path()) {
            self.sync.store = s;
            return;
        }
        let mut s = Store::default();
        s.device = sync::new_device();
        for c in &self.videos.store.channels {
            s.seed("sub", &c.id, c.record());
        }
        for l in &self.videos.store.later {
            s.seed("later", &subs::url_of(&l.key), l.record());
        }
        for (key, data) in self.watch_records() {
            s.seed("video", &key, data);
        }
        for v in self.videos.store.videos.iter().filter(|v| v.seen) {
            let url = subs::url_of(&v.id);
            s.seed("video", &url, json!({ "url": url, "title": v.title, "watched": true }));
        }
        // bisher gab es nur Gesamtsummen
        let old = std::fs::read(self.settings.data_dir.join("stats.json")).ok();
        if let Some(o) = old.and_then(|d| serde_json::from_slice::<Value>(&d).ok()).filter(|o| o["videos"].as_u64() > Some(0)) {
            let device = s.device.clone();
            s.seed("totals", &device, json!({ "videos": o["videos"], "bytes": o["bytes"], "saved": o["saved_secs"], "by_category": o["by_category"] }));
        }
        self.sync.store = s;
        self.sync.changed = true;
    }

    /// Eigene Aenderung eintragen (`null` = geloescht)
    pub(super) fn record(&mut self, kind: &str, key: &str, data: Value) {
        if self.sync.store.set(kind, key, data, now_ms()) {
            self.sync.changed = true;
            self.sync.stats_stale |= stats::KINDS.contains(&kind);
            self.sync.touched = Some(Instant::now());
        }
    }

    pub(super) fn is_watched(&self, key: &str) -> bool {
        self.sync.store.get("video", &subs::url_of(key)).is_some_and(|d| d["watched"] == true)
    }

    pub(super) fn sync_cmd(&mut self, cmd: SyncCmd) -> Result<(), String> {
        let s = &mut self.sync;
        match cmd {
            SyncCmd::Connect(address, key) => {
                let (url, key) = sync::parse_address(&address, &key)?;
                s.store.connect(url, key);
                (s.running, s.tried, s.changed) = (false, None, true);
                s.connection += 1;
                s.error.clear();
            }
            SyncCmd::Disconnect => {
                s.store.disconnect();
                (s.running, s.changed) = (false, true);
                s.connection += 1;
                s.error.clear();
            }
            SyncCmd::Now => {
                s.tried = None;
                s.error.clear();
            }
            SyncCmd::Done(connection, _) if connection != s.connection => {}
            SyncCmd::Done(_, Err(e)) => {
                s.running = false;
                s.error = e;
            }
            SyncCmd::Done(_, Ok(answer)) => {
                s.running = false;
                s.error.clear();
                let first = !s.store.joined();
                let applied = s.store.finish(answer, now_ms());
                s.store.last = now_secs();
                s.changed = true;
                if first {
                    // gleich weiter: den eigenen Bestand hinschicken
                    s.tried = None;
                }
                self.apply_remote(applied);
            }
            SyncCmd::ResetStats => {
                for kind in stats::KINDS {
                    let keys: Vec<String> = self.sync.store.all(kind).map(|(k, _)| k.clone()).collect();
                    for k in keys {
                        self.record(kind, &k, Value::Null);
                    }
                }
            }
        }
        Ok(())
    }

    /// Fremde Aenderungen in Abos, Merkliste, Gesehenes und Positionen uebernehmen
    fn apply_remote(&mut self, changes: Vec<Change>) {
        if changes.is_empty() {
            return;
        }
        let mut new_channels = Vec::new();
        for c in changes {
            let d = &c.data;
            match c.kind.as_str() {
                "sub" => {
                    // Abos ohne Kanal-ID (andere Seiten) kann FerroDL nicht abrufen; sie bleiben in der Ablage
                    let id = [text(d, "channel_id"), c.key.as_str()].into_iter().find(|i| subs::is_channel_id(i)).map(str::to_owned);
                    let Some(id) = id else { continue };
                    if d.is_null() {
                        self.drop_channel(&id);
                        continue;
                    }
                    let name = Some(text(d, "name")).filter(|n| !n.is_empty()).unwrap_or(&id);
                    if self.videos.store.add_channel(&id, name) {
                        new_channels.push(id.clone());
                    }
                    self.videos.store.set_hide_words(&id, text(d, "hide_words"));
                }
                "later" => {
                    let key = subs::key_of(&c.key);
                    let list = &mut self.videos.store.later;
                    if d.is_null() {
                        list.retain(|l| l.key != key);
                    } else {
                        let new = Later { key, title: text(d, "title").into(), channel: text(d, "channel").into() };
                        match list.iter_mut().find(|l| l.key == new.key) {
                            Some(l) => *l = new,
                            None => list.push(new),
                        }
                    }
                }
                "video" => {
                    let key = subs::key_of(&c.key);
                    let watched = d["watched"] == true;
                    if let Some(v) = self.videos.store.videos.iter_mut().find(|v| v.id == key) {
                        v.seen = watched;
                    }
                    if watched || d.is_null() {
                        self.drop_position(&key, watched);
                    } else {
                        let ms = |k: &str| (d[k].as_f64().unwrap_or(0.0).max(0.0) * 1000.0) as u64;
                        self.take_position(&key, text(d, "title"), ms("pos"), ms("dur"), d["at"].as_u64().unwrap_or(0));
                    }
                }
                k => self.sync.stats_stale |= stats::KINDS.contains(&k),
            }
        }
        self.save_watch();
        self.save_subs();
        if !new_channels.is_empty() {
            self.refresh_subs(Some(new_channels));
        }
    }

    /// Bei jedem Durchlauf: speichern und bei Bedarf abgleichen
    pub(super) fn sync_tick(&mut self) {
        let path = self.sync_path();
        let background = self.background;
        let s = &mut self.sync;
        if std::mem::take(&mut s.changed) {
            s.store.save(&path);
        }
        if s.store.url.is_empty() || s.running || !self.net.available {
            return;
        }
        let wait = |d: Duration| s.tried.is_none_or(|t| t.elapsed() >= d);
        let due = if !s.error.is_empty() {
            wait(RETRY)
        } else {
            wait(EVERY) && !background || s.touched.is_none_or(|t| t.elapsed() >= SETTLE) && wait(SETTLE) && s.store.has_unsent()
        };
        if !due {
            return;
        }
        s.running = true;
        s.tried = Some(Instant::now());
        let (request, name, connection, tx) = (s.store.request(), s.name.clone(), s.connection, self.tx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Cmd::Sync(SyncCmd::Done(connection, sync::run(request, &name))));
        });
    }

    pub(super) fn sync_view(&self) -> SyncView {
        let s = &self.sync;
        if s.store.url.is_empty() {
            return SyncView::default();
        }
        let status = if !s.error.is_empty() {
            s.error.clone()
        } else if s.store.last == 0 {
            "Wird verbunden…".into()
        } else {
            format!("Zuletzt abgeglichen {}", subs::relative(s.store.last, now_secs()))
        };
        SyncView { server: s.store.url.clone(), status, error: !s.error.is_empty() }
    }

    /// Statistik, nur wenn sie sich geaendert hat
    pub(super) fn stats_view(&mut self) -> Option<StatsView> {
        std::mem::take(&mut self.sync.stats_stale).then(|| stats::view(&self.sync.store))
    }
}

/// Position (ms) zwischen geschnittener Fassung und Original umrechnen
pub(super) fn ms_to_original(ms: u64, cuts: &[(f64, f64)]) -> u64 {
    (to_original(ms as f64 / 1000.0, cuts) * 1000.0).round() as u64
}

pub(super) fn ms_to_played(ms: u64, cuts: &[(f64, f64)]) -> u64 {
    (map_time(ms as f64 / 1000.0, cuts) * 1000.0).round() as u64
}
