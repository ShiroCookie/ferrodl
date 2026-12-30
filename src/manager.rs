//! Hintergrund-Thread: nimmt UI-Befehle entgegen, fragt aria2 regelmaessig ab
//! und startet fehlgeschlagene Multi-Verbindungs-Downloads mit einer Verbindung neu.

use crate::aria2::{Aria2, USER_AGENT};
use crate::multilink::{self, Kind, Multilink};
use std::sync::Arc;
use crate::multilink::NetState;
use crate::probe::{free_name_except, free_space, probe, url_filename, Probe, RangeSupport};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

mod fast;
mod history;
mod jobs;
mod notify;
pub mod stats;
pub mod sync;
pub mod videos;
mod watch;
use jobs::VideoJob;

/// Zaehlt Manager-Instanzen: ein im Hintergrund weiterlaufender Manager raeumt das Feld,
/// sobald eine neue Activity einen eigenen startet.
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct Settings {
    pub max_connections: u32,
    pub max_concurrent: u32,
    pub download_dir: PathBuf,
    pub multilink: bool,
    /// App-Datenordner (Metadaten je Download)
    pub data_dir: PathBuf,
    /// Gesamt-Tempolimit in Bytes/s, 0 = unbegrenzt
    pub speed_limit: u64,
    /// Videos: Qualitaet, Container, SponsorBlock
    pub video: crate::video::VideoSettings,
    /// ffmpeg-Programm (Android: libffmpeg.so im nativeLibraryDir)
    pub ffmpeg: PathBuf,
}

/// Optionen aus dem Hinzufuegen-Dialog
#[derive(Clone, Debug, Default)]
pub struct AddOpts {
    /// Dateiname (nur bei genau einem Link)
    pub out: Option<String>,
    /// Zielordner, sonst der Standardordner
    pub dir: Option<PathBuf>,
    pub wifi_only: bool,
    /// vorhandene Datei ueberschreiben statt automatisch umzubenennen
    pub overwrite: bool,
    /// Speicherplatz wurde im Dialog schon geprueft/bestaetigt
    pub space_confirmed: bool,
    /// als normalen Download laden, auch wenn es wie ein Video-Link aussieht
    pub no_video: bool,
    /// eigener User-Agent (Video-Streams)
    pub user_agent: Option<String>,
    /// Videos: Qualitaet nur fuer diesen Download, sonst die aus den Einstellungen
    pub quality: Option<crate::video::Quality>,
}

/// Was die App sich je Download merkt (ueberlebt Neustarts, wandert bei Neustarts zur neuen gid)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Meta {
    wifi_only: bool,
    /// von der App wegen fehlendem WLAN pausiert
    wifi_paused: bool,
    /// festgelegter Dateiname (aria2 kennt ihn bei wartenden Downloads noch nicht)
    name: Option<String>,
    /// automatische Wiederholungen bisher
    attempts: u32,
    /// Fallback auf 1 Verbindung schon passiert
    fell_back: bool,
    /// eigener User-Agent (bleibt bei Neustarts erhalten)
    user_agent: Option<String>,
    /// alle Verbindungen ueber ein Netz (Link ist an die IP gebunden, z. B. YouTube):
    /// nie ueber den Multilink-Proxy verteilen
    one_net: bool,
}

/// Fehlercodes, die nach Netzproblem aussehen: Verbindungen nicht reduzieren, sondern spaeter fortsetzen
/// (2 Timeout, 6 Netzwerkproblem, 19 DNS, 29 Server ueberlastet)
const NET_CODES: &[&str] = &["2", "6", "19", "29"];
/// automatische Wiederholungen je Download
const MAX_RETRIES: u32 = 8;

fn backoff(attempt: u32) -> Duration {
    Duration::from_secs((10u64 << attempt.min(6)).min(600))
}

pub enum Cmd {
    Add(String, AddOpts),
    Probed { id: u64, url: String, probe: Probe, opts: AddOpts },
    /// Reihenfolge in der Warteschlange: -1 hoch, +1 runter, 0 ganz nach vorn
    Move(String, i32),
    Pause(String),
    Resume(String),
    Retry(String),
    Remove(String, bool),
    /// Auswahl: der Verlauf wird dabei nur einmal gespeichert
    RemoveMany(Vec<String>, bool),
    PauseAll,
    ResumeAll,
    ClearFinished,
    Settings(Settings),
    /// Multilink (WLAN + Mobilfunk) live an/aus
    Multilink(bool),
    /// Video-Link aufgeloest (oder nicht)
    VideoExtracted { key: String, result: Result<crate::video::VideoInfo, (bool, String)> },
    /// Nachbearbeitung (SponsorBlock + ffmpeg) fertig
    VideoProcessed { key: String, result: Result<jobs::Processed, String> },
    VideoSettings(crate::video::VideoSettings),
    /// Video streamen: neuer Link bzw. Eintrag aus der Liste
    Play(String, Option<crate::video::Quality>),
    /// Tab "Videos"
    Videos(videos::VideoCmd),
    /// Abgleich mit Hyperbolic, Statistik
    Sync(sync::SyncCmd),
    PlayReady { id: String, result: Result<watch::Prepared, String> },
    /// Thread beenden und aria2 herunterfahren (Desktop)
    Quit,
    /// UI geschlossen, aria2 weiterlaufen lassen. Android: der Manager arbeitet im
    /// Hintergrund weiter, bis alle Downloads fertig sind (Vordergrund-Dienst).
    Detach,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub url: String,
    /// Aufteilung WLAN/Mobil (leer, wenn nur ein Weg genutzt wurde)
    pub links: String,
    /// Anteil Mobilfunk an den bisher geladenen Bytes (0..1), negativ = keine Anzeige
    pub mobile_share: f32,
    pub state: String,
    pub state_text: String,
    pub progress: f32,
    pub sizes: String,
    pub speed: String,
    pub eta: String,
    pub info: String,
    pub error: String,
    /// fertige Datei zum Oeffnen (leer = nichts zu oeffnen)
    pub path: String,
    /// endgueltig fehlgeschlagen (kein automatischer neuer Versuch geplant)
    pub failed: bool,
    /// gemerkte Position im Video (Millisekunden)
    pub resume_ms: u64,
}

pub struct Snapshot {
    pub rows: Vec<Row>,
    pub global: String,
    pub message: Option<String>,
    pub multilink: String,
    /// Tab "Videos", nur wenn sich etwas geaendert hat
    pub videos: Option<videos::VideosView>,
    pub stats: Option<stats::StatsView>,
    pub sync: sync::SyncView,
}

/// aria2-Fehlercodes, bei denen weniger Verbindungen nichts bringen
/// (404, Platte voll, Datei-/Ordnerfehler, Auth, falsche Optionen).
const NO_FALLBACK_CODES: &[&str] = &["3", "9", "13", "15", "16", "17", "18", "24", "28"];

const KEYS: &[&str] = &[
    "gid", "status", "totalLength", "completedLength", "downloadSpeed", "connections",
    "errorCode", "errorMessage", "files", "dir", "bittorrent",
];

pub struct Manager {
    aria: Aria2,
    settings: Settings,
    tx: Sender<Cmd>,
    rx: Receiver<Cmd>,
    on_update: Box<dyn Fn(Snapshot) + Send>,
    next_probe: u64,
    probing: Vec<(u64, String)>,
    /// Zusatzinfo pro gid (Range-Ergebnis, Fallback)
    info: HashMap<String, String>,
    /// Fehler, die bereits behandelt wurden
    handled_errors: HashSet<String>,
    /// Entfernen angefordert -> sobald gestoppt: Ergebnis loeschen (bool = Datei loeschen)
    /// (Datei loeschen?, Status beim Entfernen: enthaelt die Dateipfade)
    purge: HashMap<String, (bool, Value)>,
    pending_msg: Option<String>,
    ml: Arc<Multilink>,
    /// fuer Multilink kurz pausierte Downloads -> sofort wieder fortsetzen
    repause: HashSet<String>,
    ticks: u64,
    last_rx: ([u64; 4], Instant),
    /// geglaettete Anzeige-Raten je Netz
    shown: [f64; 4],
    /// je Download: letzte Bytezaehler und geglaettete Raten je Netz
    dl_rates: HashMap<String, ([u64; 4], [f64; 4])>,
    /// UI weg, nur noch Hintergrundbetrieb
    background: bool,
    generation: u64,
    /// zuletzt gemeldeter Stand an den Hintergrund-Dienst (laufend, Text, wach halten, Zeitpunkt)
    service_state: Option<(usize, String, bool, Instant)>,
    /// es laedt wirklich etwas: Geraet wach halten (nicht beim Warten auf ein Netz)
    awake: bool,
    /// schon gemeldete fertige/fehlgeschlagene Karten; None = noch kein erster Abgleich
    notified: Option<HashSet<String>>,
    /// laufende + wartende (nicht pausierte) Downloads beim letzten Abruf
    running: usize,
    service_text: String,
    /// es laeuft nur eine Wiedergabe, kein Download
    only_stream: bool,
    meta: HashMap<String, Meta>,
    /// fehlgeschlagene Downloads, die automatisch fortgesetzt werden: gid -> faellig ab
    retry: HashMap<String, Instant>,
    net: NetState,
    /// Video-Downloads (je Video eine Karte, Teil-Streams laufen als normale aria2-Downloads)
    jobs: Vec<VideoJob>,
    /// Video-Teile des eigenen Abschnitts-Downloaders (YouTube), gid -> Teil
    fast: HashMap<String, fast::FastPart>,
    /// fertige Downloads (bleiben ueber Neustarts erhalten)
    history: Vec<history::HistItem>,
    /// gestreamte Videos und gemerkte Positionen
    watch: watch::Watch,
    videos: videos::Videos,
    sync: sync::Sync,
}

impl Manager {
    pub fn new(
        aria: Aria2,
        settings: Settings,
        tx: Sender<Cmd>,
        rx: Receiver<Cmd>,
        on_update: Box<dyn Fn(Snapshot) + Send>,
    ) -> Self {
        Manager {
            aria,
            settings,
            tx,
            rx,
            on_update,
            next_probe: 0,
            probing: Vec::new(),
            info: HashMap::new(),
            handled_errors: HashSet::new(),
            purge: HashMap::new(),
            pending_msg: None,
            ml: multilink::global(),
            repause: HashSet::new(),
            ticks: 0,
            last_rx: ([0; 4], Instant::now()),
            shown: [0.0; 4],
            dl_rates: HashMap::new(),
            background: false,
            generation: GENERATION.fetch_add(1, Ordering::SeqCst) + 1,
            service_state: None,
            awake: false,
            notified: None,
            running: 0,
            service_text: String::new(),
            only_stream: false,
            meta: HashMap::new(),
            retry: HashMap::new(),
            net: NetState { available: true, wifi: true },
            jobs: Vec::new(),
            fast: HashMap::new(),
            history: Vec::new(),
            watch: Default::default(),
            videos: Default::default(),
            sync: Default::default(),
        }
    }

    /// Zielpfade aller noch nicht fertigen Downloads
    fn busy_paths(&self) -> HashSet<PathBuf> {
        let keys = json!(["gid", "files"]);
        let mut out = HashSet::new();
        for m in ["aria2.tellActive", "aria2.tellWaiting"] {
            let params = if m == "aria2.tellActive" { vec![keys.clone()] } else { vec![json!(0), json!(1000), keys.clone()] };
            let Ok(v) = self.aria.call(m, params) else { continue };
            for d in v.as_array().into_iter().flatten() {
                let paths: Vec<&str> = d["files"].as_array().into_iter().flatten()
                    .filter_map(|f| f["path"].as_str().filter(|p| !p.is_empty()))
                    .collect();
                if !paths.is_empty() {
                    out.extend(paths.into_iter().map(PathBuf::from));
                    continue;
                }
                // wartend: Pfad steht noch nicht fest, aber dir + out aus den Optionen
                let Some(gid) = d["gid"].as_str() else { continue };
                if let Ok(o) = self.aria.call("aria2.getOption", vec![json!(gid)]) {
                    if let (Some(dir), Some(name)) = (o["dir"].as_str(), o["out"].as_str()) {
                        out.insert(Path::new(dir).join(name));
                    }
                }
            }
        }
        out
    }

    /// Download ist weg: alles vergessen, was die App dazu weiss
    fn drop_gid(&mut self, gid: &str) {
        self.info.remove(gid);
        self.retry.remove(gid);
        self.ml.set_wifi_only(gid, false);
        if self.meta.remove(gid).is_some() {
            self.save_meta();
        }
    }

    /// Meldung fuer den Nutzer, ohne eine wartende zu verdraengen
    fn add_message(&mut self, msg: String) {
        self.pending_msg = Some(match self.pending_msg.take() {
            Some(old) => format!("{old}\n{msg}"),
            None => msg,
        });
    }

    /// Datei aus dem App-Ordner; ist sie defekt, erfaehrt es der Nutzer
    fn load_file<T: serde::de::DeserializeOwned>(&mut self, path: &Path) -> Option<T> {
        crate::files::read(path).unwrap_or_else(|e| {
            self.add_message(e);
            None
        })
    }

    fn meta_path(&self) -> PathBuf {
        self.settings.data_dir.join("downloads.json")
    }

    fn save_meta(&self) {
        crate::files::write(&self.meta_path(), &self.meta);
    }

    fn meta_mut(&mut self, gid: &str) -> &mut Meta {
        self.meta.entry(gid.to_string()).or_default()
    }

    /// Globale aria2-Optionen aus den Einstellungen
    fn apply_global(&self) -> Result<(), String> {
        let limit = if self.settings.speed_limit == 0 { "0".to_string() } else { self.settings.speed_limit.to_string() };
        crate::chunked::set_limit(self.settings.speed_limit);
        self.aria.call(
            "aria2.changeGlobalOption",
            vec![json!({
                "max-concurrent-downloads": self.settings.max_concurrent.to_string(),
                "dir": self.settings.download_dir.display().to_string(),
                "max-overall-download-limit": limit,
            })],
        )?;
        Ok(())
    }

    pub fn run(mut self) {
        self.ml.set_enabled(self.settings.multilink);
        let path = self.meta_path();
        self.meta = self.load_file(&path).unwrap_or_default();
        for (gid, m) in &self.meta {
            if m.wifi_only {
                self.ml.set_wifi_only(gid, true);
            }
        }
        if let Err(e) = self.apply_global() {
            self.add_message(e);
        }
        self.load_jobs();
        self.load_history();
        self.load_sync();
        self.ml.refresh();
        self.net = self.ml.net_state();
        let tick = Duration::from_millis(700);
        let mut last = Instant::now() - tick;
        loop {
            let wait = tick.saturating_sub(last.elapsed());
            if self.background {
                // Neue Activity mit eigenem Manager? Dann uebernimmt der.
                if GENERATION.load(Ordering::SeqCst) != self.generation {
                    return;
                }
                // Ergebnisse eigener Threads (Video aufgeloest, ffmpeg fertig, Link geprueft)
                // muessen auch ohne UI ankommen, sonst wird nie etwas fertig.
                let mut next = self.rx.recv_timeout(wait).ok();
                if GENERATION.load(Ordering::SeqCst) != self.generation {
                    return;
                }
                while let Some(cmd) = next {
                    if let Err(e) = self.handle(cmd) {
                        self.pending_msg = Some(e);
                    }
                    next = self.rx.try_recv().ok();
                }
                self.publish();
                last = Instant::now();
                if self.running == 0 {
                    // alles fertig: Dienst beenden, Thread beenden
                    self.report_service(true);
                    let _ = self.aria.call("aria2.saveSession", vec![]);
                    return;
                }
                continue;
            }
            match self.rx.recv_timeout(wait) {
                Ok(Cmd::Quit) => {
                    self.report_service(true);
                    self.aria.shutdown();
                    return;
                }
                Ok(Cmd::Detach) | Err(RecvTimeoutError::Disconnected) => {
                    let _ = self.aria.call("aria2.saveSession", vec![]);
                    // Desktop nur zum Testen (examples/headless.rs, DETACH=1)
                    let keep = cfg!(target_os = "android") || std::env::var_os("FERRODL_BACKGROUND_TEST").is_some();
                    if keep && self.running > 0 {
                        self.background = true;
                        continue;
                    }
                    return;
                }
                Ok(cmd) => {
                    if let Err(e) = self.handle(cmd) {
                        self.pending_msg = Some(e);
                    }
                    self.publish();
                    last = Instant::now();
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.publish();
                    last = Instant::now();
                }
            }
        }
    }

    fn handle(&mut self, cmd: Cmd) -> Result<(), String> {
        match cmd {
            Cmd::Add(text, opts) => {
                for url in text.split_whitespace() {
                    let url = url.to_string();
                    if !opts.no_video && crate::video::is_video_url(&url) {
                        self.start_video(url, &opts);
                        continue;
                    }
                    self.next_probe += 1;
                    let id = self.next_probe;
                    self.probing.push((id, url.clone()));
                    let tx = self.tx.clone();
                    let opts = opts.clone();
                    std::thread::spawn(move || {
                        let probe = probe(&url, USER_AGENT);
                        let _ = tx.send(Cmd::Probed { id, url, probe, opts });
                    });
                }
            }
            Cmd::Probed { id, url, probe, opts } => {
                self.probing.retain(|(i, _)| *i != id);
                // Speicherplatz (im Dialog schon bestaetigt -> nicht nochmal blockieren)
                let dir = opts.dir.clone().unwrap_or_else(|| self.settings.download_dir.clone());
                if let (false, Some(size), Some(free)) = (opts.space_confirmed, probe.size, free_space(&dir)) {
                    if size > free {
                        return Err(format!(
                            "Nicht genug Speicher für {}: benötigt {}, frei {}",
                            opts.out.clone().or(probe.filename.clone()).unwrap_or_else(|| url_name(&url)),
                            human(size),
                            human(free)
                        ));
                    }
                }
                let max = self.settings.max_connections.clamp(1, 16);
                let (conns, info) = match &probe.ranges {
                    RangeSupport::Yes => (max, format!("Range ✓ – {max} Verbindung(en)")),
                    RangeSupport::No => (1, "Server ohne Range-Support – 1 Verbindung".to_string()),
                    RangeSupport::Unknown(why) => (
                        max,
                        format!("Range-Prüfung nicht möglich ({why}) – {max} Verbindung(en), Fallback aktiv"),
                    ),
                };
                // Zielnamen selbst festlegen: aria2 benennt nur gegen vorhandene Dateien um, zwei
                // gleichzeitig gestartete Downloads mit gleichem Namen landeten sonst in derselben Datei.
                let mut opts = opts;
                let name = opts.out.clone().or(probe.filename.clone()).or_else(|| url_filename(&url));
                if let Some(name) = name {
                    let busy = self.busy_paths();
                    let taken = |p: &Path| busy.contains(p);
                    let target = dir.join(&name);
                    // vorhandene Teildatei (.aria2): dort fortsetzen
                    let partial = dir.join(format!("{name}.aria2")).exists();
                    let free = if taken(&target) || (target.exists() && !partial && !opts.overwrite) {
                        free_name_except(&dir, &name, taken)
                    } else {
                        name
                    };
                    opts.out = Some(free);
                }
                let meta = Meta { wifi_only: opts.wifi_only, name: opts.out.clone(), ..Default::default() };
                let gid = self.add_uri(&url, conns, &opts, meta)?;
                self.info.insert(gid, info);
            }
            // Video-Karten: Befehl auf die Teil-Downloads anwenden
            cmd @ (Cmd::Pause(_) | Cmd::Resume(_) | Cmd::Move(..) | Cmd::Retry(_) | Cmd::Remove(..))
                if self.is_job_cmd(&cmd) =>
            {
                return self.job_cmd(cmd);
            }
            Cmd::Pause(gid) => {
                self.aria.call("aria2.pause", vec![json!(gid)])?;
                // vom Nutzer pausiert: nicht automatisch wieder starten
                if let Some(m) = self.meta.get_mut(&gid).filter(|m| m.wifi_paused) {
                    m.wifi_paused = false;
                    self.save_meta();
                }
            }
            Cmd::Resume(gid) => {
                if self.meta.get(&gid).is_some_and(|m| m.wifi_only) && !self.net.wifi {
                    self.meta_mut(&gid).wifi_paused = true;
                    self.save_meta();
                    return Err("Kein WLAN – dieser Download startet automatisch, sobald WLAN da ist.".into());
                }
                self.aria.call("aria2.unpause", vec![json!(gid)])?;
                if let Some(m) = self.meta.get_mut(&gid).filter(|m| m.wifi_paused) {
                    m.wifi_paused = false;
                    self.save_meta();
                }
            }
            Cmd::Move(gid, how) => {
                let (pos, mode) = if how == 0 { (0, "POS_SET") } else { (how, "POS_CUR") };
                self.aria.call("aria2.changePosition", vec![json!(gid), json!(pos), json!(mode)])?;
            }
            Cmd::PauseAll => {
                self.fast_pause_all(true);
                self.aria.call("aria2.pauseAll", vec![])?;
                self.meta.values_mut().for_each(|m| m.wifi_paused = false);
                self.save_meta();
            }
            Cmd::ResumeAll => {
                self.fast_pause_all(false);
                self.aria.call("aria2.unpauseAll", vec![])?;
            }
            Cmd::Retry(gid) => {
                let st = self.aria.call("aria2.tellStatus", vec![json!(gid), json!(KEYS)])?;
                let conns = self.connections_of(&gid);
                self.retry.remove(&gid);
                let new = self.readd(&st, conns)?;
                self.meta_mut(&new).attempts = 0;
                self.save_meta();
                let old_info = self.info.remove(&gid).unwrap_or_default();
                self.info.insert(new, if old_info.is_empty() { "Erneut gestartet".into() } else { old_info });
            }
            Cmd::RemoveMany(ids, delete) => {
                let ids = self.history_remove(ids, delete);
                for id in ids {
                    if let Err(e) = self.handle(Cmd::Remove(id, delete)) {
                        self.pending_msg = Some(e);
                    }
                }
            }
            Cmd::Remove(gid, delete) => {
                if history::is_history(&gid) {
                    self.history_remove(vec![gid], delete);
                    return Ok(());
                }
                if let Some(id) = gid.strip_prefix("probe:") {
                    let id: u64 = id.parse().unwrap_or(0);
                    self.probing.retain(|(i, _)| *i != id);
                    return Ok(());
                }
                let st = self.aria.call("aria2.tellStatus", vec![json!(gid), json!(KEYS)])?;
                match st["status"].as_str().unwrap_or("") {
                    "active" | "waiting" | "paused" => {
                        self.aria.call("aria2.forceRemove", vec![json!(gid)])?;
                        self.purge.insert(gid, (delete, st));
                    }
                    _ => {
                        self.aria.call("aria2.removeDownloadResult", vec![json!(gid)])?;
                        if delete {
                            delete_files(&st);
                        }
                        self.drop_gid(&gid);
                    }
                }
            }
            Cmd::ClearFinished => {
                self.clear_finished_jobs();
                self.history_clear();
                let stopped = self.aria.call("aria2.tellStopped", vec![json!(0), json!(1000), json!(["gid", "status"])])?;
                for s in stopped.as_array().into_iter().flatten() {
                    if s["status"] == "complete" {
                        if let Some(g) = s["gid"].as_str() {
                            let _ = self.aria.call("aria2.removeDownloadResult", vec![json!(g)]);
                            self.drop_gid(g);
                        }
                    }
                }
            }
            Cmd::Settings(s) => {
                std::fs::create_dir_all(&s.download_dir)
                    .map_err(|e| format!("Ordner {} nicht nutzbar: {e}", s.download_dir.display()))?;
                self.settings = s;
                self.apply_global()?;
            }
            Cmd::Multilink(on) => {
                self.settings.multilink = on;
                self.ml.set_enabled(on);
                self.reconnect_multi()?;
            }
            Cmd::VideoExtracted { key, result } => self.video_extracted(key, result)?,
            Cmd::VideoProcessed { key, result } => self.video_processed(key, result),
            Cmd::Play(url, quality) => self.play_url(url, quality)?,
            Cmd::Videos(c) => self.video_cmd(c)?,
            Cmd::Sync(c) => self.sync_cmd(c)?,
            Cmd::PlayReady { id, result } => self.play_ready(id, result),
            Cmd::VideoSettings(v) => self.settings.video = v,
            Cmd::Quit | Cmd::Detach => {}
        }
        Ok(())
    }

    /// Laufende Multi-Verbindungs-Downloads kurz pausieren und fortsetzen, damit ihre
    /// Verbindungen sofort neu (und neu verteilt) aufgebaut werden. Fortschritt bleibt erhalten.
    fn reconnect_multi(&mut self) -> Result<(), String> {
        let active = self.aria.call("aria2.tellActive", vec![json!(["gid"])])?;
        for g in active.as_array().into_iter().flatten().filter_map(|v| v["gid"].as_str()) {
            if self.connections_of(g) > 1 && self.aria.call("aria2.pause", vec![json!(g)]).is_ok() {
                self.repause.insert(g.to_string());
            }
        }
        Ok(())
    }

    fn add_uri(&mut self, url: &str, conns: u32, add: &AddOpts, meta: Meta) -> Result<String, String> {
        let dir = add.dir.clone().unwrap_or_else(|| self.settings.download_dir.clone());
        std::fs::create_dir_all(&dir).map_err(|e| format!("Ordner {} nicht nutzbar: {e}", dir.display()))?;
        let mut opts = json!({
            "dir": dir.display().to_string(),
            "split": conns.to_string(),
            "max-connection-per-server": conns.to_string(),
        });
        if add.overwrite {
            opts["allow-overwrite"] = json!("true");
            opts["auto-file-renaming"] = json!("false");
        }
        // Nur Downloads mit mehreren Verbindungen laufen ueber den Multilink-Proxy
        // (Nur-WLAN auch an IP-gebundenen Links: der Proxy haelt sie dann komplett im WLAN)
        let via_proxy = if meta.one_net { meta.wifi_only } else { conns > 1 || meta.wifi_only };
        if let (true, Some(proxy)) = (via_proxy, self.ml.proxy_url()) {
            opts["all-proxy"] = json!(proxy);
            opts["proxy-method"] = json!("tunnel");
            // eigene gid, die aria2 als Proxy-Benutzer mitschickt -> Bytes je Download und Netz
            let gid = new_gid();
            opts["gid"] = json!(gid);
            opts["all-proxy-user"] = json!(gid);
            opts["all-proxy-passwd"] = json!("ferrodl");
        }
        if let Some(o) = add.out.as_deref().filter(|o| !o.is_empty()) {
            opts["out"] = json!(o);
        }
        if let Some(ua) = add.user_agent.as_deref() {
            opts["user-agent"] = json!(ua);
        }
        let gid = self.aria.call("aria2.addUri", vec![json!([url]), opts])?;
        let gid = gid.as_str().map(str::to_owned).ok_or("addUri: keine gid")?;
        self.ml.set_wifi_only(&gid, meta.wifi_only);
        self.meta.insert(gid.clone(), meta);
        self.save_meta();
        Ok(gid)
    }

    fn connections_of(&self, gid: &str) -> u32 {
        self.aria
            .call("aria2.getOption", vec![json!(gid)])
            .ok()
            .and_then(|o| o["max-connection-per-server"].as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(1)
    }

    /// Legt einen gestoppten Download mit `conns` Verbindungen neu an. Teildatei und
    /// .aria2-Steuerdatei bleiben liegen: aria2 setzt dort fort, wo er war.
    fn readd(&mut self, st: &Value, conns: u32) -> Result<String, String> {
        let gid = st["gid"].as_str().unwrap_or_default().to_string();
        let file = &st["files"][0];
        let url = file["uris"][0]["uri"]
            .as_str()
            .ok_or("Kein HTTP/FTP-Link vorhanden (Torrent/Metalink kann nicht neu gestartet werden)")?
            .to_string();
        let path = file["path"].as_str().unwrap_or("");
        let out = std::path::Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string());
        if st["status"] == "active" || st["status"] == "waiting" || st["status"] == "paused" {
            self.aria.call("aria2.forceRemove", vec![json!(gid)])?;
            // kurz warten, bis aria2 den Download wirklich gestoppt hat
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(100));
                let s = self.aria.call("aria2.tellStatus", vec![json!(gid), json!(["status"])])?;
                if s["status"] == "removed" {
                    break;
                }
            }
        }
        let _ = self.aria.call("aria2.removeDownloadResult", vec![json!(gid)]);
        let dir = st["dir"].as_str().filter(|d| !d.is_empty()).map(PathBuf::from);
        let meta = self.meta.remove(&gid).unwrap_or_default();
        self.ml.set_wifi_only(&gid, false);
        let add = AddOpts { out, dir, user_agent: meta.user_agent.clone(), ..Default::default() };
        let new = self.add_uri(&url, conns, &add, meta)?;
        self.remap_part(&gid, &new);
        Ok(new)
    }

    /// Fehlerbehandlung:
    /// - Netzfehler -> spaeter automatisch fortsetzen (Backoff, wartet auf Netz/WLAN)
    /// - sonstiger Fehler mit >1 Verbindung -> einmalig Fallback auf 1 Verbindung
    /// - danach -> ebenfalls automatisch wiederholen, bis MAX_RETRIES
    fn check_fallback(&mut self, st: &Value) {
        let gid = st["gid"].as_str().unwrap_or_default().to_string();
        if self.handled_errors.contains(&gid) {
            return;
        }
        self.handled_errors.insert(gid.clone());
        let code = st["errorCode"].as_str().unwrap_or("");
        if NO_FALLBACK_CODES.contains(&code) || st.get("bittorrent").is_some() {
            return;
        }
        // Netzstatus frisch holen: der Fehler kommt oft vor der naechsten Routine-Abfrage
        self.ml.refresh();
        self.net = self.ml.net_state();
        // "1 / No URI available" ohne Netz ist auch ein Netzproblem
        let net_error = NET_CODES.contains(&code) || !self.net.available;
        let meta = self.meta.get(&gid).cloned().unwrap_or_default();
        if !net_error && self.video_part_failed(&gid, code) {
            return;
        }
        if !net_error && !meta.fell_back && self.connections_of(&gid) > 1 {
            let reason = st["errorMessage"].as_str().unwrap_or("").to_string();
            match self.readd(st, 1) {
                Ok(new) => {
                    self.meta_mut(&new).fell_back = true;
                    self.save_meta();
                    self.info.remove(&gid);
                    self.info.insert(
                        new,
                        format!("Fallback: weiter mit 1 Verbindung (Fehler {code}: {reason})"),
                    );
                }
                Err(e) => self.pending_msg = Some(format!("Fallback fehlgeschlagen: {e}")),
            }
            return;
        }
        if meta.attempts < MAX_RETRIES {
            self.retry.insert(gid, Instant::now() + backoff(meta.attempts));
        }
    }

    /// Faellige automatische Wiederholungen ausfuehren (nur mit Netz bzw. WLAN)
    fn run_retries(&mut self) -> bool {
        let now = Instant::now();
        let due: Vec<String> = self.retry.iter().filter(|(_, t)| **t <= now).map(|(g, _)| g.clone()).collect();
        let mut changed = false;
        for gid in due {
            let meta = self.meta.get(&gid).cloned().unwrap_or_default();
            if !self.net.available || (meta.wifi_only && !self.net.wifi) {
                continue; // wartet auf Netz
            }
            self.retry.remove(&gid);
            let Ok(st) = self.aria.call("aria2.tellStatus", vec![json!(gid), json!(KEYS)]) else { continue };
            if st["status"] != "error" {
                continue;
            }
            let conns = self.connections_of(&gid);
            match self.readd(&st, conns) {
                Ok(new) => {
                    let n = meta.attempts + 1;
                    self.meta_mut(&new).attempts = n;
                    self.save_meta();
                    let old = self.info.remove(&gid).unwrap_or_default();
                    let base = old.split(" · Automatisch fortgesetzt").next().unwrap_or("").to_string();
                    let sep = if base.is_empty() { "" } else { " · " };
                    self.info.insert(new, format!("{base}{sep}Automatisch fortgesetzt (Versuch {n}/{MAX_RETRIES})"));
                    changed = true;
                }
                Err(e) => self.pending_msg = Some(format!("Fortsetzen fehlgeschlagen: {e}")),
            }
        }
        changed
    }

    /// "Nur WLAN": ohne WLAN pausieren, mit WLAN wieder starten
    fn apply_wifi_only(&mut self, active: &Value, waiting: &Value) {
        let mut dirty = false;
        let list: Vec<(String, String)> = active.as_array().into_iter().flatten()
            .chain(waiting.as_array().into_iter().flatten())
            .filter_map(|v| Some((v["gid"].as_str()?.to_string(), v["status"].as_str()?.to_string())))
            .collect();
        for (gid, status) in list {
            let Some(m) = self.meta.get(&gid).cloned() else { continue };
            if !m.wifi_only {
                continue;
            }
            if !self.net.wifi && (status == "active" || status == "waiting") {
                if self.aria.call("aria2.pause", vec![json!(gid)]).is_ok() {
                    self.meta_mut(&gid).wifi_paused = true;
                    dirty = true;
                }
            } else if self.net.wifi && m.wifi_paused && status == "paused"
                && self.aria.call("aria2.unpause", vec![json!(gid)]).is_ok()
            {
                self.meta_mut(&gid).wifi_paused = false;
                dirty = true;
            }
        }
        if dirty {
            self.save_meta();
        }
    }

    /// Android: Vordergrund-Dienst an die Zahl laufender Downloads anpassen.
    /// Textaenderungen hoechstens alle 2 s, damit die Benachrichtigung nicht flackert.
    fn report_service(&mut self, stop: bool) {
        let running = if stop { 0 } else { self.running };
        let awake = !stop && self.awake;
        let text = self.service_text.clone();
        let due = match &self.service_state {
            // erster Abgleich immer: evtl. laeuft der Dienst noch von einem frueheren Manager
            None => true,
            Some((n, t, a, at)) => {
                *n != running
                    || *a != awake
                    || (*t != text && at.elapsed() >= Duration::from_secs(2))
                    // Wach-Sperre laeuft auf der Java-Seite nach einigen Minuten ab: erneuern
                    || (awake && at.elapsed() >= Duration::from_secs(60))
            }
        };
        if !due {
            return;
        }
        #[cfg(target_os = "android")]
        crate::android_share::update_service(running, !stop && self.only_stream, &text, awake);
        self.service_state = Some((running, text, awake, Instant::now()));
    }

    fn publish(&mut self) {
        match self.aria.ensure_running() {
            Ok(true) => self.pending_msg = Some("aria2c war abgestürzt und wurde neu gestartet.".into()),
            Ok(false) => {}
            Err(e) => {
                (self.on_update)(Snapshot {
                    rows: Vec::new(),
                    global: "aria2 nicht erreichbar".into(),
                    message: Some(e),
                    multilink: String::new(),
                    videos: None,
                    stats: None,
                    sync: Default::default(),
                });
                return;
            }
        }

        let active = self.aria.call("aria2.tellActive", vec![json!(KEYS)]);
        let waiting = self.aria.call("aria2.tellWaiting", vec![json!(0), json!(1000), json!(KEYS)]);
        let stopped = self.aria.call("aria2.tellStopped", vec![json!(0), json!(1000), json!(KEYS)]);
        let (Ok(active), Ok(waiting), Ok(stopped)) = (active, waiting, stopped) else {
            return;
        };
        let stopped: Vec<Value> = stopped.as_array().cloned().unwrap_or_default();

        // Entfernte Downloads aufraeumen, Fehler -> Fallback
        let mut changed = false;
        for st in &stopped {
            let gid = st["gid"].as_str().unwrap_or_default().to_string();
            if let Some((delete, _)) = self.purge.remove(&gid) {
                let _ = self.aria.call("aria2.removeDownloadResult", vec![json!(gid)]);
                if delete {
                    delete_files(st);
                }
                self.drop_gid(&gid);
                changed = true;
            } else if st["status"] == "error" && !self.handled_errors.contains(&gid) {
                self.check_fallback(st);
                changed = true;
            }
        }
        // Metadaten zu Downloads, die aria2 nicht mehr kennt, wegraeumen
        if self.ticks % 20 == 1 {
            let known: HashSet<String> = active.as_array().into_iter().flatten()
                .chain(waiting.as_array().into_iter().flatten())
                .chain(stopped.iter())
                .filter_map(|v| v["gid"].as_str().map(str::to_owned))
                .collect();
            let stale: Vec<String> = self.meta.keys().filter(|g| !known.contains(*g)).cloned().collect();
            for g in stale {
                self.drop_gid(&g);
            }
        }
        // Entfernte pausierte/wartende Downloads hinterlassen in aria2 kein Ergebnis, sie
        // verschwinden einfach: dann mit den beim Entfernen gemerkten Pfaden aufraeumen.
        if !self.purge.is_empty() {
            let known: HashSet<&str> = active.as_array().into_iter().flatten()
                .chain(waiting.as_array().into_iter().flatten())
                .chain(stopped.iter())
                .filter_map(|v| v["gid"].as_str())
                .collect();
            let gone: Vec<String> = self.purge.keys().filter(|g| !known.contains(g.as_str())).cloned().collect();
            for gid in gone {
                if let Some((delete, st)) = self.purge.remove(&gid) {
                    if delete {
                        delete_files(&st);
                    }
                    self.drop_gid(&gid);
                }
            }
        }
        if changed {
            // Liste neu laden, damit der neu gestartete Download sofort erscheint
            return self.publish();
        }

        // fuer Multilink pausierte Downloads wieder starten
        for v in waiting.as_array().into_iter().flatten() {
            let g = v["gid"].as_str().unwrap_or_default();
            if v["status"] == "paused" && self.repause.remove(g) {
                let _ = self.aria.call("aria2.unpause", vec![json!(g)]);
            }
        }
        self.ticks += 1;
        if self.ticks.is_multiple_of(4) {
            // Netzstatus (~3 s): fuer Multilink, "Nur WLAN" und automatisches Fortsetzen
            self.ml.refresh();
            self.net = self.ml.net_state();
        }
        self.apply_wifi_only(&active, &waiting);
        if self.run_retries() {
            return self.publish();
        }
        // Langsames Netz erkannt oder Sperre abgelaufen -> neu verteilen
        if self.ml.evaluate() {
            let _ = self.reconnect_multi();
        }

        let mut rows: Vec<Row> = self
            .probing
            .iter()
            .map(|(id, url)| Row {
                id: format!("probe:{id}"),
                name: url_name(url),
                state: "probing".into(),
                state_text: "Prüfe Server…".into(),
                progress: -1.0,
                info: url.clone(),
                url: url.clone(),
                ..Default::default()
            })
            .collect();
        let all: Vec<&Value> = active.as_array().into_iter().flatten()
            .chain(waiting.as_array().into_iter().flatten())
            .chain(stopped.iter().rev())
            .collect();
        self.update_dl_rates(&all);
        // Video-Teile nicht einzeln zeigen, sondern je Video eine Karte
        let parts = self.part_gids();
        self.fast_tick();
        let by_gid: HashMap<String, Value> = all
            .iter()
            .filter_map(|v| Some((v["gid"].as_str()?.to_string(), (*v).clone())))
            .chain(self.fast_values())
            .filter(|(g, _)| parts.contains(g))
            .collect();
        let (job_top, job_done) = self.update_jobs(&by_gid);
        rows.extend(job_top);
        for v in all {
            if v["gid"].as_str().is_some_and(|g| parts.contains(g)) {
                continue;
            }
            // Fertig: in den Verlauf (aria2 vergisst ihn sonst beim Beenden)
            if v["status"] == "complete" && self.record_complete(v) {
                continue;
            }
            rows.push(self.make_row(v));
        }
        // fertige Videos und Verlauf gemeinsam, neueste zuerst
        let mut finished = job_done;
        finished.extend(self.history_rows());
        self.poll_player();
        finished.sort_by(|a, b| b.0.cmp(&a.0));
        rows.extend(finished.into_iter().map(|(_, r)| r));
        self.add_resume(&mut rows);
        self.notify_changes(&rows);

        let global = match self.aria.call("aria2.getGlobalStat", vec![]) {
            Ok(g) => {
                let speed = num(&g["downloadSpeed"]) + self.fast_activity().1;
                let mut t = format!(
                    "↓ {}/s · {} aktiv · {} wartend",
                    human(speed),
                    g["numActive"].as_str().unwrap_or("0"),
                    g["numWaiting"].as_str().unwrap_or("0")
                );
                if self.settings.speed_limit > 0 {
                    t.push_str(&format!(" · Limit {}/s", human(self.settings.speed_limit)));
                }
                if !self.net.available {
                    t.push_str(" · kein Netz");
                }
                t
            }
            Err(_) => String::new(),
        };
        let (fast_running, fast_busy) = (self.fast_activity().0, self.fast_busy());
        let loading = active.as_array().map_or(0, Vec::len)
            + waiting
                .as_array()
                .into_iter()
                .flatten()
                .filter(|v| v["status"] == "waiting")
                .count()
            + self.probing.len()
            // Video wird aufgeloest oder nachbearbeitet
            + self.jobs_busy()
            + self.watch_preparing();
        let (streaming, stream_busy) = crate::stream::activity();
        // Beim Warten auf Netz/WLAN darf das Geraet schlafen
        self.awake = loading > 0
            || fast_busy
            || stream_busy
            || self.retry.keys().any(|g| {
                self.net.available && (self.net.wifi || !self.meta.get(g).is_some_and(|m| m.wifi_only))
            });
        self.running = loading
            // wartet auf WLAN oder automatische Wiederholung: Dienst am Leben halten
            + self.meta.values().filter(|m| m.wifi_paused).count()
            + self.retry.len()
            // eigener Abschnitts-Downloader (YouTube)
            + fast_running;
        self.only_stream = streaming && self.running == 0;
        // mpv holt die Daten ueber FerroDL: solange im Hintergrund weiterlaufen
        self.running += streaming as usize;
        self.service_text = if self.only_stream { "Video wird an den Player übertragen".into() } else { global.clone() };
        self.report_service(false);
        let multilink = self.multilink_status();
        self.videos_tick();
        let videos = self.videos_view();
        self.sync_tick();
        let (stats, sync) = (self.stats_view(), self.sync_view());
        (self.on_update)(Snapshot { rows, global, message: self.pending_msg.take(), multilink, videos, stats, sync });
    }

    fn multilink_status(&mut self) -> String {
        let now = self.ml.rx_counters();
        let secs = self.last_rx.1.elapsed().as_secs_f64().max(0.1);
        for i in 0..4 {
            let r = (now[i] - self.last_rx.0[i]) as f64 / secs;
            self.shown[i] = 0.6 * self.shown[i] + 0.4 * r;
        }
        let rates: Vec<u64> = self.shown.iter().map(|r| *r as u64).collect();
        self.last_rx = (now, Instant::now());
        if !self.ml.proxy_ok {
            return format!("Nicht verfügbar (Port {} belegt)", multilink::PROXY_PORT);
        }
        let paths = self.ml.paths();
        let names: Vec<&str> = paths.iter().map(|p| p.kind.label()).collect();
        if !self.ml.enabled() {
            return if names.len() >= 2 {
                format!("Aus · verfügbar: {}", names.join(" + "))
            } else {
                "Aus".into()
            };
        }
        if paths.len() < 2 {
            return "An · nur ein Netz aktiv (WLAN und mobile Daten einschalten)".into();
        }
        let mut kinds: Vec<Kind> = paths.iter().map(|p| p.kind).collect();
        kinds.dedup();
        let parts: Vec<String> = kinds
            .iter()
            .map(|k| format!("{} {}/s", k.label(), human(rates[*k as usize])))
            .collect();
        let mut s = format!("An · {}", parts.join(" · "));
        if let Some((k, secs)) = self.ml.blocked() {
            s.push_str(&format!(" – {} zu langsam, gemieden (neuer Test in {secs} s)", k.label()));
        }
        s
    }

    fn update_dl_rates(&mut self, all: &[&Value]) {
        let secs = 0.7_f64; // Takt der Abfrage
        let mut seen = HashSet::new();
        for v in all {
            let gid = v["gid"].as_str().unwrap_or_default();
            seen.insert(gid.to_string());
            let Some(now) = self.ml.per_download(gid) else { continue };
            let e = self.dl_rates.entry(gid.to_string()).or_insert((now, [0.0; 4]));
            for i in 0..4 {
                let r = now[i].saturating_sub(e.0[i]) as f64 / secs;
                e.1[i] = 0.6 * e.1[i] + 0.4 * r;
            }
            e.0 = now;
        }
        // entfernte Downloads vergessen
        let gone: Vec<String> = self.dl_rates.keys().filter(|g| !seen.contains(*g)).cloned().collect();
        for g in gone {
            self.dl_rates.remove(&g);
            self.ml.forget(&g);
        }
    }

    /// "WLAN 31,2 MB (78 %) · 2,1 MB/s   Mobil 8,6 MB (22 %) · 0,6 MB/s"
    fn link_split(&self, gid: &str, active: bool) -> (String, f32) {
        let Some((tot, rates)) = self.dl_rates.get(gid) else { return (String::new(), -1.0) };
        let kinds = [Kind::Default, Kind::Wifi, Kind::Cellular, Kind::Other];
        let used: Vec<usize> = (0..4).filter(|&i| tot[i] > 0).collect();
        if used.len() < 2 {
            return (String::new(), -1.0);
        }
        let sum: u64 = tot.iter().sum();
        let parts: Vec<String> = used
            .iter()
            .map(|&i| {
                let pct = (tot[i] as f64 * 100.0 / sum as f64).round();
                let mut p = format!("{} {} ({pct:.0} %)", kinds[i].label(), human(tot[i]));
                if active {
                    p.push_str(&format!(" · {}/s", human(rates[i] as u64)));
                }
                p
            })
            .collect();
        (parts.join("   "), tot[Kind::Cellular as usize] as f32 / sum as f32)
    }

    fn make_row(&self, v: &Value) -> Row {
        let gid = v["gid"].as_str().unwrap_or_default().to_string();
        let status = v["status"].as_str().unwrap_or("").to_string();
        let total = num(&v["totalLength"]);
        let done = num(&v["completedLength"]);
        let speed = num(&v["downloadSpeed"]);
        let conns = num(&v["connections"]);
        let path = v["files"][0]["path"].as_str().unwrap_or("");
        let name = if let Some(bt) = v["bittorrent"]["info"]["name"].as_str() {
            bt.to_string()
        } else if !path.is_empty() {
            std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
        } else if let Some(n) = self.meta.get(&gid).and_then(|m| m.name.clone()) {
            n
        } else {
            url_name(v["files"][0]["uris"][0]["uri"].as_str().unwrap_or("?"))
        };
        let state_text = match status.as_str() {
            "active" => "Lädt",
            "waiting" => "Wartet",
            "paused" => "Pausiert",
            "error" => "Fehler",
            "complete" => "Fertig",
            "removed" => "Abgebrochen",
            _ => "?",
        }
        .to_string();
        let progress = if total > 0 { done as f32 / total as f32 } else if status == "complete" { 1.0 } else { -1.0 };
        let sizes = if total > 0 { format!("{} / {}", human(done), human(total)) } else { human(done) };
        let (speed_s, eta) = if status == "active" {
            let eta = if speed > 0 && total > done { fmt_eta((total - done) / speed) } else { String::new() };
            (format!("{}/s", human(speed)), eta)
        } else {
            (String::new(), String::new())
        };
        let meta = self.meta.get(&gid).cloned().unwrap_or_default();
        let mut state_text = state_text;
        if status == "paused" && meta.wifi_paused {
            state_text = "Wartet auf WLAN".into();
        }
        if let Some(due) = self.retry.get(&gid) {
            state_text = if !self.net.available {
                "Wartet auf Netz".into()
            } else if meta.wifi_only && !self.net.wifi {
                "Wartet auf WLAN".into()
            } else {
                let s = due.saturating_duration_since(Instant::now()).as_secs();
                format!("Neuer Versuch in {s} s")
            };
        }
        let mut info = self.info.get(&gid).cloned().unwrap_or_default();
        if meta.wifi_only {
            info = if info.is_empty() { "Nur WLAN".into() } else { format!("Nur WLAN · {info}") };
        }
        if status == "active" {
            if !info.is_empty() {
                info.push_str(" · ");
            }
            info.push_str(&format!("{conns} Verbindung(en) aktiv"));
        }
        if status == "complete" && !path.is_empty() {
            info = path.to_string();
        }
        let error = if status == "error" {
            format!(
                "Fehler {}: {}",
                v["errorCode"].as_str().unwrap_or("?"),
                v["errorMessage"].as_str().unwrap_or("")
            )
        } else {
            String::new()
        };
        let url = v["files"][0]["uris"][0]["uri"].as_str().unwrap_or_default().to_string();
        let (links, mobile_share) = self.link_split(&gid, status == "active");
        // Oeffnen: nur fertige Einzeldateien (Torrents haben einen Ordner)
        let open_path = if status == "complete" && v["bittorrent"].is_null() { path.to_string() } else { String::new() };
        let failed = status == "error" && !self.retry.contains_key(&gid);
        Row { id: gid, failed, name, url, links, mobile_share, state: status, state_text, progress, sizes, speed: speed_s, eta, info, error, path: open_path, resume_ms: 0 }
    }
}

fn new_gid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    format!("{:016x}", h.finish() | (1 << 63))
}

fn delete_files(st: &Value) {
    for f in st["files"].as_array().into_iter().flatten() {
        if let Some(p) = f["path"].as_str().filter(|p| !p.is_empty()) {
            if let Err(e) = std::fs::remove_file(p) {
                crate::log_msg(&format!("Loeschen fehlgeschlagen: {p}: {e}"));
            }
            let _ = std::fs::remove_file(format!("{p}.aria2"));
        }
    }
}

fn num(v: &Value) -> u64 {
    v.as_str().and_then(|s| s.parse().ok()).unwrap_or(0)
}

fn url_name(url: &str) -> String {
    let no_query = url.split(['?', '#']).next().unwrap_or(url);
    no_query
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(url)
        .to_string()
}

pub fn human(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]).replace('.', ",") }
}

fn fmt_eta(s: u64) -> String {
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formatting() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(1536), "1,5 KB");
        assert_eq!(fmt_eta(65), "1:05");
        assert_eq!(fmt_eta(3725), "1:02:05");
        assert_eq!(url_name("https://x.org/a/file.zip?x=1"), "file.zip");
    }
}
