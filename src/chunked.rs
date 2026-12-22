//! Eigener Abschnitts-Downloader fuer YouTube-Streams.
//!
//! YouTube drosselt lange Einzelanfragen auf wenige MB/s. aria2 fragt pro Verbindung grosse
//! Stuecke an (Dateigroesse / Verbindungen) und wird deshalb ebenfalls gebremst. Hier holen
//! mehrere Threads nacheinander kurze Abschnitte (10 MiB) per `Range`, wie yt-dlp es tut.
//! Gemessen: eine lange Anfrage ~3 MB/s, 8 Verbindungen mit 10-MiB-Abschnitten ~125 MB/s.
//!
//! Sicherheit (der Downloader laedt nur Bytes in eine Datei, er fuehrt nie etwas aus):
//! - nur `https` und nur Hosts aus einer festen Liste (YouTube-Videoserver), auch bei
//!   Umleitungen; keine Zugangsdaten in der URL, kein anderer Port
//! - Umleitungen werden selbst verfolgt (hoechstens 5) und jedes Ziel neu geprueft
//! - Gesamtgroesse muss plausibel sein (hoechstens 64 GiB) und darf sich nicht aendern;
//!   jede Antwort muss `206` mit genau dem angefragten Bereich sein, gelesen wird hoechstens
//!   die angefragte Laenge (ein Server kann also nicht mehr schreiben, als erwartet)
//! - keine Kompression (`identity`), komprimierte Antworten werden abgelehnt
//! - Zielpfad bestimmt allein die App; ein Symlink an dieser Stelle wird abgelehnt
//! - TLS-Zertifikate werden immer geprueft (rustls, Standardeinstellung von ureq)
//!
//! Multilink: Mit Proxy laufen die Verbindungen ueber den lokalen Multilink-Proxy (verteilt
//! auf WLAN + Mobilfunk bzw. haelt Nur-WLAN-Downloads im WLAN). YouTube-Links sind an die IP
//! des Abrufs gebunden; lehnt der Server eine Verbindung ueber den Proxy ab, laeuft dieser
//! Download ab dann direkt (Standardnetz). Wird er auch dort abgelehnt, ist der Link abgelaufen.
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const CHUNK: u64 = 10 * 1024 * 1024;
const MAX_TOTAL: u64 = 64 * 1024 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
/// Versuche pro Abschnitt, bevor der Download als fehlgeschlagen gilt
const MAX_TRIES: u32 = 8;

/// Erlaubte Hosts (exakt oder als Subdomain)
const ALLOWED_HOSTS: &[&str] = &["googlevideo.com"];

/// Tempolimit fuer alle Abschnitts-Downloads zusammen (Bytes/s, 0 = aus)
static LIMIT: AtomicU64 = AtomicU64::new(0);
/// Token-Bucket: (letzte Auffuellung, verfuegbare Bytes)
static BUCKET: Mutex<Option<(Instant, f64)>> = Mutex::new(None);

pub fn set_limit(bytes_per_sec: u64) {
    LIMIT.store(bytes_per_sec, Ordering::Relaxed);
}

/// Nach `n` gelesenen Bytes ggf. warten, damit das Tempolimit eingehalten wird
fn throttle(n: usize) {
    let lim = LIMIT.load(Ordering::Relaxed) as f64;
    if lim <= 0.0 {
        return;
    }
    let wait = {
        let mut b = BUCKET.lock().unwrap();
        let now = Instant::now();
        let (last, tokens) = b.get_or_insert((now, lim / 4.0));
        *tokens = (*tokens + now.duration_since(*last).as_secs_f64() * lim).min(lim / 4.0) - n as f64;
        *last = now;
        (*tokens < 0.0).then(|| Duration::from_secs_f64(-*tokens / lim))
    };
    if let Some(d) = wait {
        std::thread::sleep(d.min(Duration::from_secs(5)));
    }
}

/// Darf dieser Link mit dem Abschnitts-Downloader geladen werden?
pub fn allowed(url: &str) -> bool {
    check_url(url).is_ok()
}

fn check_url(url: &str) -> Result<(), String> {
    let uri: ureq::http::Uri = url.parse().map_err(|_| "Ungültiger Link".to_string())?;
    let auth = uri.authority().ok_or("Link ohne Host")?;
    if auth.as_str().contains('@') {
        return Err("Link mit Zugangsdaten abgelehnt".into());
    }
    let host = auth.host().to_ascii_lowercase();
    #[cfg(not(target_os = "android"))]
    if test_host_ok(&uri, &host) {
        return Ok(());
    }
    if uri.scheme_str() != Some("https") {
        return Err("Nur https-Links erlaubt".into());
    }
    if auth.port_u16().is_some_and(|p| p != 443) {
        return Err("Unerwarteter Port".into());
    }
    if !ALLOWED_HOSTS.iter().any(|d| host == *d || host.ends_with(&format!(".{d}"))) {
        return Err(format!("Server {host} ist nicht erlaubt"));
    }
    Ok(())
}

/// Nur fuer Tests am PC: lokaler Server (`FERRODL_CHUNKED_TEST=1`)
#[cfg(not(target_os = "android"))]
fn test_host_ok(uri: &ureq::http::Uri, host: &str) -> bool {
    std::env::var_os("FERRODL_CHUNKED_TEST").is_some() && uri.scheme_str() == Some("http") && host == "127.0.0.1"
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Running,
    Paused,
    Done,
    /// Text, und ob der Link abgelaufen/abgelehnt ist (dann neu aufloesen)
    Failed(String, bool),
}

/// Aktueller Stand fuer die Anzeige
#[derive(Clone, Debug)]
pub struct Status {
    pub state: State,
    pub total: u64,
    pub done: u64,
    pub speed: u64,
    /// Hinweis fuer die Karte, z. B. warum Multilink fuer diesen Download aus ist
    pub note: Option<String>,
}

/// Merkt sich, welche Abschnitte fertig sind (Fortsetzen nach Abbruch/Neustart)
#[derive(Serialize, Deserialize, Default)]
struct Progress {
    total: u64,
    chunk: u64,
    done: Vec<bool>,
}

pub fn state_file(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.chunks", path.display()))
}

struct Shared {
    url: String,
    /// Ziel der letzten Umleitung (spart pro Abschnitt einen Umweg)
    resolved: Mutex<Option<String>>,
    ua: String,
    path: PathBuf,
    /// lokaler Multilink-Proxy (mit Kennung), None = direkt
    proxy: Option<String>,
    /// Nur-WLAN: niemals ohne Proxy (sonst koennte Mobilfunk genutzt werden)
    proxy_required: bool,
    /// Proxy-Weg wurde abgelehnt (anderes Netz = andere IP) -> direkt laden
    proxy_bad: AtomicBool,
    /// Verbindungsfehler ueber den Proxy; ab 3 wird direkt geladen
    proxy_errors: AtomicU64,
    proxy_note: Mutex<Option<String>>,
    conns: usize,
    stop: AtomicBool,
    done_bytes: AtomicU64,
    total: AtomicU64,
    state: Mutex<State>,
    progress: Mutex<Progress>,
    /// naechster zu holender Abschnitt
    next: Mutex<usize>,
    rate: Mutex<(Instant, u64, f64)>,
}

impl Shared {
    fn new(url: &str, ua: &str, path: &Path, conns: usize, proxy: Option<String>, proxy_required: bool) -> Shared {
        Shared {
            url: url.to_string(),
            resolved: Mutex::new(None),
            ua: ua.to_string(),
            path: path.to_path_buf(),
            proxy,
            proxy_required,
            proxy_bad: AtomicBool::new(false),
            proxy_errors: AtomicU64::new(0),
            proxy_note: Mutex::new(None),
            conns: conns.clamp(1, 16),
            stop: AtomicBool::new(false),
            done_bytes: AtomicU64::new(0),
            total: AtomicU64::new(0),
            state: Mutex::new(State::Running),
            progress: Mutex::new(Progress::default()),
            next: Mutex::new(0),
            rate: Mutex::new((Instant::now(), 0, 0.0)),
        }
    }
}

/// Eine Quelle zum Streamen (stream.rs): gleiche Regeln wie beim Herunterladen, nur ohne Datei
pub struct Source {
    shared: Shared,
    agents: Agents,
}

pub type Body = ureq::BodyReader<'static>;

impl Source {
    pub fn new(url: &str, ua: &str) -> Source {
        let shared = Shared::new(url, ua, Path::new(""), 1, None, false);
        let agents = Agents::new(&shared, false);
        Source { shared, agents }
    }

    /// Bereich `a..=b`: (Daten, Gesamtgroesse). Fehler: Text und ob der Link abgelaufen ist.
    pub fn range(&self, a: u64, b: u64) -> Result<(Body, u64), Fail> {
        let (resp, url) = get_range(&self.agents, &self.shared, a, b)?;
        let total = match (resp.status().as_u16(), content_range(&resp)) {
            (206, Some((x, _, t))) if x == a && t > 0 && t <= MAX_TOTAL => t,
            _ => return Err(("Unerwartete Antwort auf Teil-Anfrage".into(), false)),
        };
        check_body(&resp)?;
        if url != self.shared.url {
            *self.shared.resolved.lock().unwrap() = Some(url);
        }
        Ok((resp.into_body().into_reader(), total))
    }
}

pub struct Download {
    shared: Arc<Shared>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Download {
    /// Startet (oder setzt fort). `path` muss im Arbeitsordner der App liegen.
    /// `proxy`: Multilink-Proxy-URL; `proxy_required` bei Nur-WLAN (dann nie direkt).
    pub fn start(url: &str, ua: &str, path: &Path, conns: usize, proxy: Option<String>, proxy_required: bool) -> Download {
        let shared = Arc::new(Shared::new(url, ua, path, conns, proxy, proxy_required));
        let s = shared.clone();
        let main = std::thread::spawn(move || {
            if let Err((msg, expired)) = run(&s) {
                if !s.stop.load(Ordering::Relaxed) {
                    *s.state.lock().unwrap() = State::Failed(msg, expired);
                }
            }
        });
        Download { shared, threads: vec![main] }
    }

    pub fn status(&self) -> Status {
        let s = &self.shared;
        let done = s.done_bytes.load(Ordering::Relaxed);
        let mut r = s.rate.lock().unwrap();
        let dt = r.0.elapsed().as_secs_f64();
        if dt >= 1.0 {
            let inst = done.saturating_sub(r.1) as f64 / dt;
            r.2 = if r.2 == 0.0 { inst } else { r.2 * 0.5 + inst * 0.5 };
            *r = (Instant::now(), done, r.2);
        }
        let state = s.state.lock().unwrap().clone();
        let speed = if state == State::Running { r.2 as u64 } else { 0 };
        let note = s.proxy_note.lock().unwrap().clone();
        Status { state, total: s.total.load(Ordering::Relaxed), done, speed, note }
    }

    /// Anhalten (Pause/Entfernen). Fertige Abschnitte bleiben gespeichert. Blockiert nicht:
    /// die Threads beenden sich beim naechsten Lesen (laufende Abschnitte werden verworfen).
    pub fn stop(&mut self, paused: bool) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.threads.clear();
        let mut st = self.shared.state.lock().unwrap();
        if *st == State::Running {
            *st = if paused { State::Paused } else { State::Failed("Abgebrochen".into(), false) };
        }
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

pub type Fail = (String, bool);

/// Verbindungen eines Threads: ueber den Proxy und/oder direkt
struct Agents {
    proxied: Option<ureq::Agent>,
    direct: ureq::Agent,
}

/// Harte Zeitgrenzen je Anfrage (inkl. Proxy-Tunnel und TLS), damit nichts endlos haengt
const PROBE_LIMIT: Duration = Duration::from_secs(20);
const CHUNK_LIMIT_PROXY: Duration = Duration::from_secs(180);
const CHUNK_LIMIT_DIRECT: Duration = Duration::from_secs(600);

impl Agents {
    fn new(s: &Shared, probe: bool) -> Agents {
        let (lp, ld) = if probe { (PROBE_LIMIT, PROBE_LIMIT) } else { (CHUNK_LIMIT_PROXY, CHUNK_LIMIT_DIRECT) };
        let proxied = s.proxy.as_deref().and_then(|p| ureq::Proxy::new(p).ok()).map(|p| agent(Some(p), lp));
        // "direkt" = ohne Multilink, ein evtl. vom System gesetzter Proxy gilt weiter
        Agents { proxied, direct: agent(ureq::Proxy::try_from_env(), ld) }
    }

    /// (Agent, ueber Proxy?)
    fn pick(&self, s: &Shared) -> Result<(&ureq::Agent, bool), Fail> {
        match &self.proxied {
            Some(a) if !s.proxy_bad.load(Ordering::Relaxed) => Ok((a, true)),
            _ if s.proxy_required => Err(("Nur WLAN: Verbindung über WLAN nicht möglich".into(), false)),
            _ => Ok((&self.direct, false)),
        }
    }
}

/// Multilink fuer diesen Download abschalten (Grund wird auf der Karte gezeigt)
fn proxy_off(s: &Shared, why: &str) {
    if !s.proxy_bad.swap(true, Ordering::Relaxed) {
        *s.proxy_note.lock().unwrap() = Some(format!("Multilink für dieses Video aus: {why}"));
    }
}

fn agent(proxy: Option<ureq::Proxy>, limit: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(proxy)
        .timeout_global(Some(limit))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(30 * 60)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into()
}

/// Holt einen Bereich; folgt Umleitungen selbst und prueft jedes Ziel.
/// Rueckgabe: Antwort mit Status 206/200 und die tatsaechlich genutzte URL.
fn get_range(agents: &Agents, s: &Shared, a: u64, b: u64) -> Result<(ureq::http::Response<ureq::Body>, String), Fail> {
    let (agent, via_proxy) = agents.pick(s)?;
    let mut url = s.resolved.lock().unwrap().clone().unwrap_or_else(|| s.url.clone());
    let mut tried_original = url == s.url;
    let mut hops = 0;
    loop {
        check_url(&url).map_err(|e| (e, false))?;
        let resp = agent
            .get(&url)
            .header("User-Agent", &s.ua)
            .header("Range", &format!("bytes={a}-{b}"))
            .header("Accept-Encoding", "identity")
            .call()
            .map_err(|e| {
                // Multilink-Weg klappt wiederholt nicht (z. B. Mobilfunk weg): direkt weiter
                if via_proxy && !s.proxy_required && s.proxy_errors.fetch_add(1, Ordering::Relaxed) >= 2 {
                    proxy_off(s, &format!("Verbindungsfehler ({e})"));
                }
                (format!("Verbindung: {e}"), false)
            })?;
        let code = resp.status().as_u16();
        match code {
            301 | 302 | 303 | 307 | 308 => {
                hops += 1;
                if hops > MAX_REDIRECTS {
                    return Err(("Zu viele Umleitungen".into(), false));
                }
                let loc = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .ok_or(("Umleitung ohne Ziel".to_string(), false))?;
                url = join_url(&url, loc).ok_or(("Ungültiges Umleitungsziel".to_string(), false))?;
            }
            // Gespeichertes Umleitungsziel abgelaufen: noch einmal ueber den Originallink
            403 | 404 | 410 if !tried_original => {
                tried_original = true;
                url = s.url.clone();
                *s.resolved.lock().unwrap() = None;
            }
            // Ueber den Proxy (evtl. anderes Netz) abgelehnt: ab jetzt direkt versuchen
            403 if via_proxy && !s.proxy_required => {
                proxy_off(s, "YouTube lehnt das andere Netz ab");
                return Err(("Anderes Netz abgelehnt, lade direkt weiter".into(), false));
            }
            // Link abgelaufen oder an andere IP gebunden -> neu aufloesen
            403 | 404 | 410 => return Err((format!("Server lehnt ab (HTTP {code}), Link wird erneuert"), true)),
            200 | 206 => return Ok((resp, url)),
            _ => return Err((format!("HTTP {code}"), false)),
        }
    }
}

fn join_url(base: &str, loc: &str) -> Option<String> {
    if loc.starts_with("https://") || loc.starts_with("http://") {
        return Some(loc.to_string());
    }
    let uri: ureq::http::Uri = base.parse().ok()?;
    let origin = format!("{}://{}", uri.scheme_str()?, uri.authority()?);
    if loc.starts_with("//") {
        Some(format!("{}:{loc}", uri.scheme_str()?))
    } else if loc.starts_with('/') {
        Some(format!("{origin}{loc}"))
    } else {
        None
    }
}

/// "bytes 0-99/1234" -> (0, 99, 1234)
fn content_range(resp: &ureq::http::Response<ureq::Body>) -> Option<(u64, u64, u64)> {
    let v = resp.headers().get("content-range")?.to_str().ok()?;
    let v = v.strip_prefix("bytes ")?;
    let (range, total) = v.split_once('/')?;
    let (a, b) = range.split_once('-')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?, total.trim().parse().ok()?))
}

fn check_body(resp: &ureq::http::Response<ureq::Body>) -> Result<(), Fail> {
    let enc = resp.headers().get("content-encoding").and_then(|v| v.to_str().ok()).unwrap_or("identity");
    if !enc.eq_ignore_ascii_case("identity") {
        return Err((format!("Unerwartete Kodierung {enc}"), false));
    }
    Ok(())
}

fn open_target(path: &Path) -> Result<File, Fail> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(("Ziel ist ein Symlink – abgelehnt".into(), false));
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| (format!("Datei: {e}"), false))
}

fn save_progress(s: &Shared) {
    let p = s.progress.lock().unwrap();
    if let Ok(d) = serde_json::to_vec(&*p) {
        let sf = state_file(&s.path);
        let tmp = PathBuf::from(format!("{}.tmp", sf.display()));
        if std::fs::write(&tmp, d).is_ok() {
            let _ = std::fs::rename(&tmp, &sf);
        }
    }
}

fn run(s: &Arc<Shared>) -> Result<(), Fail> {
    let agents = Agents::new(s, true);
    // Gesamtgroesse. Klappt das ueber Multilink nicht (Fehler, Zeitueberschreitung, Ablehnung),
    // laeuft dieser Download ohne Multilink.
    let via_proxy = agents.proxied.is_some() && !s.proxy_required;
    let (resp, url) = match get_range(&agents, s, 0, 0) {
        Err((msg, false)) if via_proxy => {
            proxy_off(s, &msg);
            get_range(&agents, s, 0, 0)?
        }
        r => r?,
    };
    let total = match (resp.status().as_u16(), content_range(&resp)) {
        (206, Some((0, 0, t))) => t,
        _ => return Err(("Server unterstützt keine Teil-Anfragen".into(), false)),
    };
    drop(resp);
    if url != s.url {
        *s.resolved.lock().unwrap() = Some(url);
    }
    if total == 0 || total > MAX_TOTAL {
        return Err((format!("Unplausible Größe ({total} Bytes)"), false));
    }
    if let Some(free) = s.path.parent().and_then(crate::probe::free_space) {
        let have = std::fs::metadata(&s.path).map(|m| m.len()).unwrap_or(0);
        if free + have < total {
            return Err(("Nicht genug Speicherplatz".into(), false));
        }
    }
    s.total.store(total, Ordering::Relaxed);

    // Fortsetzen, wenn Statusdatei zur Datei passt
    let n = total.div_ceil(CHUNK) as usize;
    let sf = state_file(&s.path);
    let old: Option<Progress> = std::fs::read(&sf).ok().and_then(|d| serde_json::from_slice(&d).ok());
    let resume = old.filter(|p| p.total == total && p.chunk == CHUNK && p.done.len() == n && s.path.exists());
    let progress = resume.unwrap_or(Progress { total, chunk: CHUNK, done: vec![false; n] });
    let done_bytes: u64 =
        progress.done.iter().enumerate().filter(|(_, d)| **d).map(|(i, _)| chunk_len(i, total)).sum();
    s.done_bytes.store(done_bytes, Ordering::Relaxed);
    *s.progress.lock().unwrap() = progress;
    // Statusdatei vor der Datei anlegen: ohne sie gilt eine vorhandene Datei als fertig
    save_progress(s);
    let file = open_target(&s.path)?;
    if file.metadata().map(|m| m.len()).unwrap_or(0) != total {
        file.set_len(total).map_err(|e| (format!("Datei: {e}"), false))?;
    }
    let file = Arc::new(file);

    let workers: Vec<_> = (0..s.conns.min(n))
        .map(|_| {
            let s = s.clone();
            let file = file.clone();
            std::thread::spawn(move || worker(&s, &file))
        })
        .collect();
    let mut first_err = None;
    for w in workers {
        if let Ok(Err(e)) = w.join() {
            first_err.get_or_insert(e);
        }
    }
    if s.stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    if let Some(e) = first_err {
        return Err(e);
    }
    if s.progress.lock().unwrap().done.iter().all(|d| *d) {
        let _ = file.sync_all();
        let _ = std::fs::remove_file(&sf);
        *s.state.lock().unwrap() = State::Done;
        Ok(())
    } else {
        Err(("Unvollständig".into(), false))
    }
}

fn chunk_len(i: usize, total: u64) -> u64 {
    let a = i as u64 * CHUNK;
    (total - a).min(CHUNK)
}

/// Naechsten offenen Abschnitt nehmen
fn claim(s: &Shared) -> Option<usize> {
    let p = s.progress.lock().unwrap();
    let mut next = s.next.lock().unwrap();
    while *next < p.done.len() && p.done[*next] {
        *next += 1;
    }
    if *next >= p.done.len() {
        return None;
    }
    let i = *next;
    *next += 1;
    Some(i)
}

fn worker(s: &Shared, file: &File) -> Result<(), Fail> {
    let agents = Agents::new(s, false);
    let total = s.total.load(Ordering::Relaxed);
    while let Some(i) = claim(s) {
        let mut tries = 0;
        loop {
            if s.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let was_bad = s.proxy_bad.load(Ordering::Relaxed);
            match fetch_chunk(&agents, s, file, i, total) {
                Ok(()) => break,
                // gerade auf "direkt" umgestellt: sofort erneut, zaehlt nicht als Fehlversuch
                Err(_) if !was_bad && s.proxy_bad.load(Ordering::Relaxed) => continue,
                Err((msg, expired)) => {
                    tries += 1;
                    if expired || tries >= MAX_TRIES {
                        // andere Threads anhalten, Fehler melden
                        s.stop.store(true, Ordering::Relaxed);
                        return Err((msg, expired));
                    }
                    let wait = Duration::from_secs((1u64 << tries.min(5)).min(30));
                    let until = Instant::now() + wait;
                    while Instant::now() < until && !s.stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
            }
        }
        s.progress.lock().unwrap().done[i] = true;
        save_progress(s);
    }
    Ok(())
}

fn fetch_chunk(agents: &Agents, s: &Shared, file: &File, i: usize, total: u64) -> Result<(), Fail> {
    let a = i as u64 * CHUNK;
    let len = chunk_len(i, total);
    let b = a + len - 1;
    let (resp, url) = get_range(agents, s, a, b)?;
    if resp.status().as_u16() != 206 || content_range(&resp) != Some((a, b, total)) {
        return Err(("Server lieferte einen anderen Bereich als angefragt".into(), false));
    }
    check_body(&resp)?;
    if url != s.url {
        *s.resolved.lock().unwrap() = Some(url);
    }
    // hoechstens die angefragte Laenge lesen
    let mut body = resp.into_body().into_reader().take(len);
    let mut buf = vec![0u8; 256 * 1024];
    let mut pos = 0u64;
    loop {
        if s.stop.load(Ordering::Relaxed) {
            s.done_bytes.fetch_sub(pos, Ordering::Relaxed);
            return Err(("Angehalten".into(), false));
        }
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                s.done_bytes.fetch_sub(pos, Ordering::Relaxed);
                return Err((format!("Lesefehler: {e}"), false));
            }
        };
        if let Err(e) = write_at(file, &buf[..n], a + pos) {
            s.done_bytes.fetch_sub(pos, Ordering::Relaxed);
            return Err((format!("Schreibfehler: {e}"), false));
        }
        pos += n as u64;
        s.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
        throttle(n);
    }
    if pos != len {
        s.done_bytes.fetch_sub(pos, Ordering::Relaxed);
        return Err((format!("Abschnitt unvollständig ({pos} von {len} Bytes)"), false));
    }
    Ok(())
}

#[cfg(unix)]
fn write_at(file: &File, data: &[u8], off: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(data, off)
}

#[cfg(windows)]
fn write_at(file: &File, mut data: &[u8], mut off: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        let n = file.seek_write(data, off)?;
        data = &data[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_policy() {
        assert!(allowed("https://rr1---sn-abc.googlevideo.com/videoplayback?x=1"));
        assert!(allowed("https://googlevideo.com/a"));
        assert!(!allowed("http://rr1---sn-abc.googlevideo.com/videoplayback"));
        assert!(!allowed("https://evilgooglevideo.com/a"));
        assert!(!allowed("https://googlevideo.com.evil.org/a"));
        assert!(!allowed("https://user:pw@rr1.googlevideo.com/a"));
        assert!(!allowed("https://rr1.googlevideo.com:8443/a"));
        assert!(!allowed("file:///etc/passwd"));
        assert!(!allowed("https://example.com/a"));
    }

    #[test]
    fn redirects() {
        assert_eq!(join_url("https://a.googlevideo.com/x?y", "/z").as_deref(), Some("https://a.googlevideo.com/z"));
        assert_eq!(join_url("https://a.googlevideo.com/x", "//b.googlevideo.com/z").as_deref(), Some("https://b.googlevideo.com/z"));
        assert_eq!(join_url("https://a.googlevideo.com/x", "z"), None);
    }
}
