//! Sync mit Hyperbolic: Aenderungen von Abos, Merkliste, Gesehenem, Positionen und Statistik in
//! die Ablage (sync.rs) eintragen, abgleichen und Fremdes in FerroDLs eigene Listen uebernehmen.
use super::history::now_secs;
use super::stats::{self, StatsView};
use super::{Cmd, Manager};
use crate::subs::{self, Later};
use crate::sync::{self, now_ms, num, text, Answer, Change, Entry, Store, STATS_KINDS};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Nach einer Aenderung kurz warten, ob noch mehr kommt
const SETTLE: Duration = Duration::from_secs(3);
const EVERY: Duration = Duration::from_secs(180);
const RETRY: Duration = Duration::from_secs(60);
/// So lange nach dem letzten Abgleich bietet die Statistik "Jetzt abgleichen" an (Sekunden)
const STALE: u64 = 600;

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
    /// lange nicht abgeglichen oder fehlgeschlagen
    pub stale: bool,
    pub running: bool,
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

    /// Abos, Stellen und die Ablage laden (nach den Jobs); beim ersten Mal kommt der Bestand in die Ablage
    pub(super) fn load_sync(&mut self) {
        let watch = self.load_watch();
        let subs = self.load_subs();
        self.sync.name = device_name();
        self.sync.stats_stale = true;
        // Die Kennung steht auch einzeln: so bleibt es dasselbe Geraet, falls sync.json kaputtgeht
        let id_path = self.settings.data_dir.join("device.json");
        let path = self.sync_path();
        let loaded = crate::files::read::<Store>(&path);
        if let Ok(Some(s)) = loaded {
            if !id_path.exists() {
                crate::files::write(&id_path, &s.device);
            }
            self.sync.store = s;
            self.restore_lists(subs, watch);
            return;
        }
        if let Err(e) = loaded {
            self.add_message(format!("{e} Falls du den Sync nutzt, verbinde ihn in den Einstellungen bitte neu."));
        }
        let mut s = Store::default();
        s.device = crate::files::read(&id_path).ok().flatten().unwrap_or_else(sync::new_device);
        crate::files::write(&id_path, &s.device);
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
            s.seed("video", &url, watched_record(&url, &v.title));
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

    /// Fehlt die Datei mit den Abos oder den Stellen, steht alles noch in der Ablage. Fehlendes
    /// gilt nie als geloescht.
    fn restore_lists(&mut self, subs: bool, watch: bool) {
        let mut lost = Vec::new();
        for (kind, there) in [("sub", subs), ("later", subs), ("video", watch)] {
            if !there {
                lost.extend(self.sync.store.all(kind).map(|(key, e)| Change {
                    kind: kind.into(), key: key.clone(), updated: e.updated, device: String::new(), data: e.data.clone(),
                }));
            }
        }
        self.apply_remote(lost);
    }

    /// Eigene Aenderung eintragen (`null` = geloescht)
    pub(super) fn record(&mut self, kind: &str, key: &str, data: Value) {
        // Pfade eigener Dateien gehen niemanden etwas an
        if !data.is_null() && !key_ok(kind, key) {
            return;
        }
        if self.sync.store.set(kind, key, data, now_ms()) {
            self.sync.changed = true;
            self.sync.stats_stale |= STATS_KINDS.contains(&kind);
            self.sync.touched = Some(Instant::now());
        }
    }

    /// Alle passenden Eintraege loeschen
    pub(super) fn forget(&mut self, kind: &str, hit: impl Fn(&str, &Entry) -> bool) {
        let keys: Vec<String> = self.sync.store.all(kind).filter(|(k, e)| hit(k, e)).map(|(k, _)| k.clone()).collect();
        for k in keys {
            self.record(kind, &k, Value::Null);
        }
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
                let before = s.store.joined();
                let applied = s.store.finish(answer, now_ms());
                s.store.last = now_secs();
                s.changed = true;
                if s.store.joined() != before {
                    // gleich weiter: beigetreten -> Eigenes hinschicken; Datenbank ersetzt -> neu holen
                    s.tried = None;
                }
                self.apply_remote(applied);
            }
            SyncCmd::ResetStats => {
                for kind in STATS_KINDS {
                    self.forget(kind, |_, _| true);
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
        // Statistik beruehrt die Listen nicht; "gesehen" steht in beiden
        let video = changes.iter().any(|c| c.kind == "video");
        let subs = video || changes.iter().any(|c| c.kind == "sub" || c.kind == "later");
        for c in changes {
            // Fremde Daten: andere Geraete koennen alles Moegliche schicken. Bleibt in der Ablage.
            if !key_ok(&c.kind, &c.key) {
                continue;
            }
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
                        let new = Later { key, title: text(d, "title").into(), channel: text(d, "channel").into(), length: num(d, "duration") as u64 };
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
                        // der Player nimmt die Stelle als i32
                        let ms = |k: &str| ((num(d, k).max(0.0) * 1000.0) as u64).min(i32::MAX as u64);
                        self.take_position(&key, text(d, "title"), ms("pos"), ms("dur"), d["at"].as_u64().unwrap_or(0).min(now_secs()));
                    }
                }
                k => self.sync.stats_stale |= STATS_KINDS.contains(&k),
            }
        }
        if video {
            self.save_watch();
        }
        if subs {
            self.save_subs();
        }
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
            crate::files::write(&path, &s.store);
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
        let now = now_secs();
        let error = !s.error.is_empty();
        let stale = error || s.store.last > 0 && now.saturating_sub(s.store.last) >= STALE;
        let status = if stale && s.running {
            "Wird abgeglichen…".into()
        } else if error {
            s.error.clone()
        } else if s.store.last == 0 {
            "Wird verbunden…".into()
        } else {
            let offline = if self.net.available { "" } else { "Kein Netz · " };
            format!("{offline}Zuletzt abgeglichen {}", subs::relative(s.store.last, now))
        };
        SyncView { server: s.store.url.clone(), status, error, stale, running: s.running }
    }

    /// Statistik, nur wenn sie sich geaendert hat
    pub(super) fn stats_view(&mut self) -> Option<StatsView> {
        std::mem::take(&mut self.sync.stats_stale).then(|| stats::view(&self.sync.store))
    }
}

/// Merkliste und Positionen: der Schluessel ist die Adresse und muss ein Web-Link sein
fn key_ok(kind: &str, key: &str) -> bool {
    !matches!(kind, "later" | "video") || crate::probe::is_web(key)
}

/// Sync-Eintrag fuer ein gesehenes Video
pub(super) fn watched_record(url: &str, title: &str) -> Value {
    json!({ "url": url, "title": title, "watched": true })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::videos::VideoCmd;
    use crate::manager::Settings;
    use crate::sync::Exchange;
    use std::path::Path;

    // Dateien aus ShiroCookie/hyperbolic, sync-server/: dieselben Ablaeufe wie Server und Hyperbolic
    include!("../../tests/sync/testfaelle.rs");

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ferrodl-{name}-{}-{}", std::process::id(), sync::new_device()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn manager(dir: &Path) -> Manager {
        let settings = Settings {
            max_connections: 1, max_concurrent: 1, download_dir: dir.into(), multilink: false, data_dir: dir.into(),
            speed_limit: 0, video: Default::default(), ffmpeg: PathBuf::new(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut m = Manager::new(crate::aria2::Aria2::offline(), settings, tx, rx, Box::new(|_| {}));
        m.load_sync();
        m
    }

    fn save(m: &mut Manager) {
        m.save_watch();
        m.save_subs();
        crate::files::write(&m.sync_path(), &m.sync.store);
    }

    /// FerroDL mit seinen echten Listen, zwischen allen Schritten neu gestartet
    struct Ferro {
        dir: PathBuf,
        m: Manager,
        flight: Option<Exchange>,
    }

    impl Ferro {
        fn new() -> Ferro {
            let dir = dir("sync");
            let mut m = manager(&dir);
            m.sync.store.connect("http://x".into(), "k".into());
            Ferro { dir, m, flight: None }
        }

        fn restart(&mut self) {
            save(&mut self.m);
            self.m = manager(&self.dir);
        }
    }

    impl Drop for Ferro {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Client for Ferro {
        fn request(&mut self) -> Value {
            // mitten in einem Abruf ueber mehrere Seiten geht es dort weiter
            let fresh = Exchange::new(self.m.sync.store.request());
            let e = self.flight.take().filter(|e| e.body()["since"] != fresh.body()["since"]).unwrap_or(fresh);
            let body = e.body();
            self.flight = Some(e);
            body
        }

        fn reply(&mut self, reply: &Value) {
            let e = self.flight.take().unwrap_or_else(|| Exchange::new(self.m.sync.store.request()));
            match e.page(reply) {
                Ok(a) => {
                    self.m.sync_cmd(SyncCmd::Done(self.m.sync.connection, Ok(a))).unwrap();
                    self.restart();
                }
                Err(e) => self.flight = Some(e),
            }
        }

        fn user(&mut self, a: &Value) {
            let key = subs::key_of(text(a, "video"));
            match text(a, "was") {
                "stelle" => {
                    let ms = |k: &str| (a[k].as_f64().unwrap() * 1000.0) as u64;
                    self.m.take_position(&key, "", ms("pos"), ms("dur"), now_secs());
                    let (url, data) = self.m.watch_records().into_iter().find(|(u, _)| u == text(a, "video")).unwrap();
                    self.m.record("video", &url, data);
                }
                "gesehen" => self.m.mark_seen(&key, true),
                "abbestellen" => self.m.video_cmd(VideoCmd::Unsubscribe(text(a, "kanal").into())).unwrap(),
                "vorhanden" => {
                    // Bestand aus einer Version ohne Sync
                    self.m.videos.store.add_channel(text(a, "kanal"), "Eigener");
                    self.m.save_subs();
                    self.m = manager(&self.dir);
                    self.m.sync.store.connect("http://x".into(), "k".into());
                }
                w => panic!("unbekannt: {w}"),
            }
            self.restart();
        }

        fn state(&self) -> Value {
            let s = &self.m.sync.store;
            let seen: Vec<&String> = s.all("video").filter(|(_, e)| e.data["watched"] == true).map(|(k, _)| k).collect();
            let places: serde_json::Map<_, _> = self.m.watch_records().into_iter()
                .filter(|(_, d)| d["watched"] == false).map(|(k, d)| (k, d["pos"].clone())).collect();
            let mut subs: Vec<&String> = self.m.videos.store.channels.iter().map(|c| &c.id).collect();
            subs.sort();
            let mut later: Vec<String> = self.m.videos.store.later.iter().map(|l| subs::url_of(&l.key)).collect();
            later.sort();
            json!({ "gesehen": seen, "stelle": places, "abos": subs, "spaeter": later })
        }
    }

    #[test]
    fn shared_cases() {
        run_client(true, Ferro::new);
    }

    const VIDEO: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
    const CHANNEL: &str = "UC1234567890123456789012";

    fn filled() -> Ferro {
        let mut f = Ferro::new();
        f.request();
        f.reply(&json!({ "seq": 0 }));
        f.m.videos.store.add_channel(CHANNEL, "Kanal");
        f.m.record("sub", CHANNEL, json!({ "channel_id": CHANNEL, "name": "Kanal" }));
        f.m.video_cmd(VideoCmd::ToggleLater("aqz-KE-bpKQ".into())).unwrap();
        f.user(&json!({ "was": "stelle", "video": VIDEO, "pos": 200.0, "dur": 600.0 }));
        f.request();
        f.reply(&json!({ "seq": 3 }));
        assert!(!f.m.sync.store.has_unsent());
        f
    }

    #[test]
    fn lost_lists_come_back_and_delete_nothing() {
        for broken in [true, false] {
            let mut f = filled();
            let want = f.state();
            assert_eq!(want["stelle"][VIDEO], 200.0);
            for n in ["subs.json", "watch.json"] {
                let p = f.dir.join(n);
                if broken { std::fs::write(p, "{\"cha").unwrap() } else { std::fs::remove_file(p).unwrap() }
            }
            f.m = manager(&f.dir);
            assert_eq!(f.state(), want);
            assert_eq!(f.m.pending_msg.is_some(), broken);
            assert_eq!(f.dir.join("subs.json.defekt").exists(), broken);
            assert_eq!(f.request()["changes"], json!([]));
        }
    }

    #[test]
    fn broken_sync_file_joins_again() {
        let mut f = filled();
        let (want, device) = (f.state(), f.m.sync.store.device.clone());
        std::fs::write(f.dir.join("sync.json"), "").unwrap();
        f.m = manager(&f.dir);
        assert!(f.m.pending_msg.as_ref().unwrap().contains("verbinde"));
        assert_eq!((f.state(), &f.m.sync.store.device), (want, &device));
        f.m.sync.store.connect("http://x".into(), "k".into());
        f.flight = None;
        assert_eq!(f.request()["changes"], json!([]));
        f.reply(&json!({ "seq": 3 }));
        let sent = f.request()["changes"].as_array().unwrap().clone();
        assert!(sent.len() == 3 && sent.iter().all(|c| c["updated"] == 1 && !c["data"].is_null()));
    }

    /// Sicherung eingespielt: Loeschungen gelten weiter, fremde Statistik schickt nur ihr Geraet
    #[test]
    fn replaced_database() {
        let mut f = filled();
        let entry = |kind: &str, key: &str, updated: i64, data: Value| json!({ "kind": kind, "key": key, "updated": updated, "device": "pc", "data": data });
        f.reply(&json!({ "seq": 5, "changes": [entry("download", "1/a", 5000, json!({ "bytes": 1 }))] }));
        f.m.record("download", "2/b", json!({ "bytes": 2 }));
        f.user(&json!({ "was": "abbestellen", "kanal": CHANNEL }));
        f.request();
        f.reply(&json!({ "seq": 7 }));
        f.request();
        f.reply(&json!({ "seq": 0, "reset": true }));
        // noch waehrend des neuen Beitretens geloescht
        f.m.video_cmd(VideoCmd::ToggleLater("aqz-KE-bpKQ".into())).unwrap();
        assert_eq!(f.request(), Exchange::new(f.m.sync.store.request()).body());
        f.reply(&json!({ "seq": 1, "changes": [entry("sub", CHANNEL, 4000, json!({ "channel_id": CHANNEL, "name": "Alt" }))] }));
        assert_eq!((&f.state()["abos"], &f.state()["spaeter"]), (&json!([]), &json!([])));
        let mut sent: Vec<_> = f.request()["changes"].as_array().unwrap().iter()
            .map(|c| (c["kind"].as_str().unwrap().to_string(), c["data"].is_null())).collect();
        sent.sort();
        assert_eq!(sent, [("download".into(), false), ("later".into(), true), ("sub".into(), true), ("video".into(), false)]);
    }

    /// Ein uebernommenes Geraet darf ueber den Sync weder Dateien oeffnen noch Downloads unterschieben
    #[test]
    fn hostile_entries() {
        let mut f = filled();
        let want = f.state();
        let file = f.dir.join("geheim.mp4");
        std::fs::write(&file, "x").unwrap();
        let entry = |kind: &str, key: &str, data: Value| json!({ "kind": kind, "key": key, "updated": now_ms() + 1, "device": "x", "data": data });
        let bad = [format!("file:{}", file.display()), "file:///etc/hosts".into(), "magnet:?xt=urn:btih:1".into(), "javascript:alert(1)".into(),
            "content://sms".into(), "intent://x#Intent;end".into(), "ftp://example.com/a".into(), "--version".into(), String::new()];
        let mut changes = vec![
            entry("sub", "https://example.com/feed", json!({ "channel_id": "../../x", "url": "file:///etc/hosts", "name": "x" })),
            // riesige und unsinnige Zahlen
            entry("video", "https://youtu.be/aqz-KE-bpKQ", json!({ "pos": 1e300, "dur": 1e300, "at": u64::MAX, "title": "x" })),
            entry("download", "x/1", json!({ "timestamp": 1e300, "duration": 1e300, "bytes": 1e300, "site": "x", "title": 5 })),
            entry("stream", "x/2", json!({ "timestamp": u64::MAX, "watched": -1e300, "bytes": -5, "segments": [{ "start": 1e300, "end": -1e300 }, 7] })),
            entry("sponsor", "x/3", json!({ "timestamp": "x", "duration": "y", "segments": "z" })),
            entry("totals", "x", json!({ "videos": 1e300, "bytes": 1e300, "saved": 1e300, "by_category": 3 })),
        ];
        for b in &bad {
            for kind in ["later", "video"] {
                changes.push(entry(kind, b, json!({ "url": b, "title": "Harmlos", "pos": 100.0, "dur": 200.0, "at": 5 })));
            }
        }
        f.request();
        f.reply(&json!({ "seq": 9, "changes": changes }));
        let got = f.state();
        assert_eq!((&got["abos"], &got["spaeter"]), (&want["abos"], &want["spaeter"]));
        assert_eq!(got["stelle"].as_object().unwrap().keys().collect::<Vec<_>>(), ["https://www.youtube.com/watch?v=aqz-KE-bpKQ", VIDEO]);
        // auch keine Loeschung zurueckschicken
        assert_eq!(f.request()["changes"], json!([]));
        f.m.videos_view();
        f.m.stats_view();
        // selbst wenn so ein Eintrag schon in der Liste steht
        for b in &bad {
            assert!(f.m.video_cmd(VideoCmd::Play(b.clone())).is_err(), "{b}");
            assert!(f.m.video_cmd(VideoCmd::Load(b.clone())).is_err(), "{b}");
        }
        assert!(f.m.video_cmd(VideoCmd::Load("https://example.com/a.apk".into())).is_err());
        assert!(!video_link("javascript://youtube.com/watch?v=x") && video_link("https://youtu.be/x"));
    }

    fn video_link(url: &str) -> bool {
        crate::video::is_video_url(url)
    }
}
