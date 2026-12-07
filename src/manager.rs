//! Hintergrund-Thread: nimmt UI-Befehle entgegen, fragt aria2 regelmaessig ab
//! und startet fehlgeschlagene Multi-Verbindungs-Downloads mit einer Verbindung neu.

use crate::aria2::{Aria2, USER_AGENT};
use crate::multilink::{self, Kind, Multilink};
use std::sync::Arc;
use crate::probe::{probe, Probe, RangeSupport};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Zaehlt Manager-Instanzen: ein im Hintergrund weiterlaufender Manager raeumt das Feld,
/// sobald eine neue Activity einen eigenen startet.
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct Settings {
    pub max_connections: u32,
    pub max_concurrent: u32,
    pub download_dir: PathBuf,
    pub multilink: bool,
}

pub enum Cmd {
    Add(String),
    Probed { id: u64, url: String, probe: Probe },
    Pause(String),
    Resume(String),
    Retry(String),
    Remove(String, bool),
    PauseAll,
    ResumeAll,
    ClearFinished,
    Settings(Settings),
    /// Multilink (WLAN + Mobilfunk) live an/aus
    Multilink(bool),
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
}

pub struct Snapshot {
    pub rows: Vec<Row>,
    pub global: String,
    pub message: Option<String>,
    pub multilink: String,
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
    /// zuletzt gemeldeter Stand an den Hintergrund-Dienst (laufend, Text, Zeitpunkt)
    service_state: Option<(usize, String, Instant)>,
    /// laufende + wartende (nicht pausierte) Downloads beim letzten Abruf
    running: usize,
    service_text: String,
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
            running: 0,
            service_text: String::new(),
        }
    }

    pub fn run(mut self) {
        self.ml.set_enabled(self.settings.multilink);
        let tick = Duration::from_millis(700);
        let mut last = Instant::now() - tick;
        loop {
            let wait = tick.saturating_sub(last.elapsed());
            if self.background {
                // Neue Activity mit eigenem Manager? Dann uebernimmt der.
                if GENERATION.load(Ordering::SeqCst) != self.generation {
                    return;
                }
                std::thread::sleep(wait);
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
                    if cfg!(target_os = "android") && self.running > 0 {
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
            Cmd::Add(text) => {
                for url in text.split_whitespace() {
                    let url = url.to_string();
                    self.next_probe += 1;
                    let id = self.next_probe;
                    self.probing.push((id, url.clone()));
                    let tx = self.tx.clone();
                    std::thread::spawn(move || {
                        let probe = probe(&url, USER_AGENT);
                        let _ = tx.send(Cmd::Probed { id, url, probe });
                    });
                }
            }
            Cmd::Probed { id, url, probe } => {
                self.probing.retain(|(i, _)| *i != id);
                let max = self.settings.max_connections.clamp(1, 16);
                let (conns, info) = match &probe.ranges {
                    RangeSupport::Yes => (max, format!("Range ✓ – {max} Verbindung(en)")),
                    RangeSupport::No => (1, "Server ohne Range-Support – 1 Verbindung".to_string()),
                    RangeSupport::Unknown(why) => (
                        max,
                        format!("Range-Prüfung nicht möglich ({why}) – {max} Verbindung(en), Fallback aktiv"),
                    ),
                };
                let gid = self.add_uri(&url, conns, None)?;
                self.info.insert(gid, info);
            }
            Cmd::Pause(gid) => {
                self.aria.call("aria2.pause", vec![json!(gid)])?;
            }
            Cmd::Resume(gid) => {
                self.aria.call("aria2.unpause", vec![json!(gid)])?;
            }
            Cmd::PauseAll => {
                self.aria.call("aria2.pauseAll", vec![])?;
            }
            Cmd::ResumeAll => {
                self.aria.call("aria2.unpauseAll", vec![])?;
            }
            Cmd::Retry(gid) => {
                let st = self.aria.call("aria2.tellStatus", vec![json!(gid), json!(KEYS)])?;
                let conns = self.connections_of(&gid);
                let new = self.readd(&st, conns)?;
                let old_info = self.info.remove(&gid).unwrap_or_default();
                self.info.insert(new, if old_info.is_empty() { "Erneut gestartet".into() } else { old_info });
            }
            Cmd::Remove(gid, delete) => {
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
                        self.info.remove(&gid);
                    }
                }
            }
            Cmd::ClearFinished => {
                let stopped = self.aria.call("aria2.tellStopped", vec![json!(0), json!(1000), json!(["gid", "status"])])?;
                for s in stopped.as_array().into_iter().flatten() {
                    if s["status"] == "complete" {
                        if let Some(g) = s["gid"].as_str() {
                            let _ = self.aria.call("aria2.removeDownloadResult", vec![json!(g)]);
                            self.info.remove(g);
                        }
                    }
                }
            }
            Cmd::Settings(s) => {
                std::fs::create_dir_all(&s.download_dir)
                    .map_err(|e| format!("Ordner {} nicht nutzbar: {e}", s.download_dir.display()))?;
                self.aria.call(
                    "aria2.changeGlobalOption",
                    vec![json!({
                        "max-concurrent-downloads": s.max_concurrent.to_string(),
                        "dir": s.download_dir.display().to_string(),
                    })],
                )?;
                self.settings = s;
            }
            Cmd::Multilink(on) => {
                self.settings.multilink = on;
                self.ml.set_enabled(on);
                self.reconnect_multi()?;
            }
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

    fn add_uri(&self, url: &str, conns: u32, out: Option<&str>) -> Result<String, String> {
        let mut opts = json!({
            "dir": self.settings.download_dir.display().to_string(),
            "split": conns.to_string(),
            "max-connection-per-server": conns.to_string(),
        });
        // Nur Downloads mit mehreren Verbindungen laufen ueber den Multilink-Proxy
        if let (true, Some(proxy)) = (conns > 1, self.ml.proxy_url()) {
            opts["all-proxy"] = json!(proxy);
            opts["proxy-method"] = json!("tunnel");
            // eigene gid, die aria2 als Proxy-Benutzer mitschickt -> Bytes je Download und Netz
            let gid = new_gid();
            opts["gid"] = json!(gid);
            opts["all-proxy-user"] = json!(gid);
            opts["all-proxy-passwd"] = json!("ferrodl");
        }
        if let Some(o) = out.filter(|o| !o.is_empty()) {
            opts["out"] = json!(o);
        }
        let gid = self.aria.call("aria2.addUri", vec![json!([url]), opts])?;
        gid.as_str().map(str::to_owned).ok_or_else(|| "addUri: keine gid".into())
    }

    fn connections_of(&self, gid: &str) -> u32 {
        self.aria
            .call("aria2.getOption", vec![json!(gid)])
            .ok()
            .and_then(|o| o["max-connection-per-server"].as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(1)
    }

    /// Entfernt einen gestoppten Download (inkl. Teildatei) und legt ihn mit `conns` Verbindungen neu an.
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
        delete_files(st);
        self.add_uri(&url, conns, out.as_deref())
    }

    /// Kern der Fallback-Logik: Fehlerhafte Downloads mit >1 Verbindung werden einmalig
    /// mit genau einer Verbindung neu gestartet.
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
        if self.connections_of(&gid) <= 1 {
            return;
        }
        let reason = st["errorMessage"].as_str().unwrap_or("").to_string();
        match self.readd(st, 1) {
            Ok(new) => {
                self.info.remove(&gid);
                self.info.insert(
                    new,
                    format!("Fallback: neu gestartet mit 1 Verbindung (Fehler {code}: {reason})"),
                );
            }
            Err(e) => self.pending_msg = Some(format!("Fallback fehlgeschlagen: {e}")),
        }
    }

    /// Android: Vordergrund-Dienst an die Zahl laufender Downloads anpassen.
    /// Textaenderungen hoechstens alle 2 s, damit die Benachrichtigung nicht flackert.
    fn report_service(&mut self, stop: bool) {
        let running = if stop { 0 } else { self.running };
        let text = self.service_text.clone();
        let due = match &self.service_state {
            // erster Abgleich immer: evtl. laeuft der Dienst noch von einem frueheren Manager
            None => true,
            Some((n, t, at)) => {
                *n != running || (*t != text && at.elapsed() >= Duration::from_secs(2))
            }
        };
        if !due {
            return;
        }
        #[cfg(target_os = "android")]
        crate::android_share::update_service(running, &text);
        self.service_state = Some((running, text, Instant::now()));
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
                self.info.remove(&gid);
                changed = true;
            } else if st["status"] == "error" && !self.handled_errors.contains(&gid) {
                self.check_fallback(st);
                changed = true;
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
                    self.info.remove(&gid);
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
        if self.ml.enabled() && self.ticks.is_multiple_of(5) {
            self.ml.refresh();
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
        for v in all {
            rows.push(self.make_row(v));
        }

        let global = match self.aria.call("aria2.getGlobalStat", vec![]) {
            Ok(g) => {
                let speed = num(&g["downloadSpeed"]);
                format!(
                    "↓ {}/s · {} aktiv · {} wartend",
                    human(speed),
                    g["numActive"].as_str().unwrap_or("0"),
                    g["numWaiting"].as_str().unwrap_or("0")
                )
            }
            Err(_) => String::new(),
        };
        self.running = active.as_array().map_or(0, Vec::len)
            + waiting
                .as_array()
                .into_iter()
                .flatten()
                .filter(|v| v["status"] == "waiting")
                .count()
            + self.probing.len();
        self.service_text = global.clone();
        self.report_service(false);
        let multilink = self.multilink_status();
        (self.on_update)(Snapshot { rows, global, message: self.pending_msg.take(), multilink });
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
        let mut info = self.info.get(&gid).cloned().unwrap_or_default();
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
        Row { id: gid, name, url, links, mobile_share, state: status, state_text, progress, sizes, speed: speed_s, eta, info, error }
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
