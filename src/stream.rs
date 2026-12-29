//! Streaming an mpv: kleiner HTTP-Server auf 127.0.0.1. Er liefert eine mpv-Abspielliste (EDL),
//! in der die SponsorBlock-Stellen fehlen und Bild- und Tonspur zusammengefuehrt sind, und
//! reicht die YouTube-Daten durch: abschnittsweise wie beim Herunterladen (siehe chunked.rs),
//! und mit neuem Link, wenn der alte ablaeuft oder das Netz (und damit die IP) wechselt.
//!
//! Sicherheit: nur auf dem Geraet selbst erreichbar, und nur mit einem zufaelligen Schluessel in
//! der Adresse (andere Apps koennen ihn nicht erraten). Es gibt nur die Dateien der laufenden
//! Wiedergabe; Adressen von aussen nimmt der Server nicht an.
use crate::chunked::{self, Source, CHUNK};
use crate::video::{self, Quality, VideoInfo};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_CONNECTIONS: usize = 32;
/// Neue Versuche ohne Fortschritt, bevor eine Verbindung aufgegeben wird
const MAX_TRIES: u32 = 5;

struct Part {
    source: Arc<Source>,
    total: Option<u64>,
}

struct Session {
    url: String,
    quality: Quality,
    /// je Spur: Index in `parts` (ueber diesen Server) oder None (mpv laedt direkt)
    edl: String,
    info: VideoInfo,
    parts: Mutex<Vec<Part>>,
    /// Link-Erneuerung: (Anzahl bisher, Zeitpunkt der letzten)
    refreshed: Mutex<(u64, Option<Instant>)>,
    closed: AtomicBool,
    open: AtomicUsize,
    /// an den Player gelieferte Bytes (Statistik)
    served: AtomicU64,
    last: Mutex<Instant>,
}

struct Server {
    port: u16,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    connections: AtomicUsize,
}

static SERVER: OnceLock<Server> = OnceLock::new();

fn server() -> Result<&'static Server, String> {
    if let Some(s) = SERVER.get() {
        return Ok(s);
    }
    let l = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("Lokaler Server: {e}"))?;
    let port = l.local_addr().map_err(|e| e.to_string())?.port();
    let fresh = Server { port, sessions: Mutex::default(), connections: AtomicUsize::new(0) };
    if SERVER.set(fresh).is_ok() {
        std::thread::spawn(move || {
            for c in l.incoming() {
                let (Ok(c), Some(srv)) = (c, SERVER.get()) else {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                };
                if srv.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    srv.connections.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                std::thread::spawn(move || {
                    let _ = handle(srv, c);
                    srv.connections.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
    }
    SERVER.get().ok_or_else(|| "Lokaler Server nicht gestartet".into())
}

fn token() -> Result<String, String> {
    use ring::rand::SecureRandom;
    let mut b = [0u8; 16];
    ring::rand::SystemRandom::new().fill(&mut b).map_err(|_| "Kein Zufall verfügbar".to_string())?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// mpv-Abspielliste: je Spur dieselben Abschnitte, getrennt durch `!new_stream`
fn edl(urls: &[String], keep: &[(f64, Option<f64>)]) -> String {
    let mut o = String::from("# mpv EDL v0\n");
    for (i, u) in urls.iter().enumerate() {
        if i > 0 {
            o.push_str("!new_stream\n");
        }
        o.push_str("!no_chapters\n");
        for (a, b) in keep {
            // %Laenge% davor: Sonderzeichen in der Adresse bleiben woertlich
            o.push_str(&format!("%{}%{u},{a:.3}", u.len()));
            if let Some(b) = b {
                o.push_str(&format!(",{:.3}", b - a));
            }
            o.push('\n');
        }
    }
    o
}

/// Wiedergabe vorbereiten; Rueckgabe ist die Adresse fuer mpv. Sie endet auf `id`, damit die
/// Rueckmeldung (Position) zugeordnet werden kann. Eine fruehere Wiedergabe endet damit.
pub fn start(info: VideoInfo, url: &str, quality: Quality, keep: &[(f64, Option<f64>)], id: &str) -> Result<String, String> {
    let srv = server()?;
    let token = token()?;
    let base = format!("http://127.0.0.1:{}/{token}", srv.port);
    let mut parts = Vec::new();
    let mut urls = Vec::new();
    for s in &info.streams {
        if chunked::allowed(&s.url) {
            urls.push(format!("{base}/{}", parts.len()));
            parts.push(Part { source: Arc::new(Source::new(&s.url, &info.user_agent)), total: None });
        } else {
            urls.push(s.url.clone());
        }
    }
    let session = Session {
        url: url.to_string(),
        quality,
        edl: edl(&urls, keep),
        info,
        parts: Mutex::new(parts),
        refreshed: Mutex::new((0, None)),
        closed: AtomicBool::new(false),
        open: AtomicUsize::new(0),
        served: AtomicU64::new(0),
        last: Mutex::new(Instant::now()),
    };
    // die alte bleibt fuer ihre Schlussmeldung stehen (gelieferte Bytes, siehe `stop`)
    let mut all = srv.sessions.lock().unwrap();
    for old in all.values() {
        old.closed.store(true, Ordering::Relaxed);
    }
    all.insert(token, Arc::new(session));
    Ok(format!("{base}/{id}"))
}

/// Player wurde geschlossen (`url` = Adresse aus `start`). Rueckgabe: gelieferte Bytes
pub fn stop(url: &str) -> u64 {
    let Some(srv) = SERVER.get() else { return 0 };
    let mut bytes = 0;
    srv.sessions.lock().unwrap().retain(|t, s| {
        let hit = url.contains(t.as_str());
        s.closed.fetch_or(hit, Ordering::Relaxed);
        if hit {
            bytes += s.served.load(Ordering::Relaxed);
        }
        !hit
    });
    bytes
}

/// (Wiedergabe laeuft noch, es fliessen gerade Daten). Meldet sich der Player nie zurueck,
/// endet die Wiedergabe nach einer Weile ohne Zugriff von selbst.
pub fn activity() -> (bool, bool) {
    let Some(srv) = SERVER.get() else { return (false, false) };
    let mut all = srv.sessions.lock().unwrap();
    all.retain(|_, s| {
        let idle = s.last.lock().unwrap().elapsed();
        // offene Verbindung = pausiert, sonst ist alles geladen oder der Player weg
        let max = if s.open.load(Ordering::Relaxed) > 0 { 3 * 3600 } else { 20 * 60 };
        let keep = idle < Duration::from_secs(max);
        s.closed.fetch_or(!keep, Ordering::Relaxed);
        keep
    });
    let mut live = all.values().filter(|s| !s.closed.load(Ordering::Relaxed)).peekable();
    let any = live.peek().is_some();
    let busy = live.any(|s| s.last.lock().unwrap().elapsed() < Duration::from_secs(120));
    (any, busy)
}

struct Open<'a>(&'a Session);
impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::Relaxed);
    }
}

fn handle(srv: &Server, mut c: TcpStream) -> std::io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(15)))?;
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = c.read(&mut buf)?;
        if n == 0 || head.len() > 16 * 1024 {
            return Ok(());
        }
        head.extend_from_slice(&buf[..n]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    let mut seg = path.trim_start_matches('/').splitn(2, '/');
    let (token, name) = (seg.next().unwrap_or(""), seg.next().unwrap_or(""));
    let session = srv.sessions.lock().unwrap().get(token).cloned();
    let Some(s) = session.filter(|s| matches!(method, "GET" | "HEAD") && !s.closed.load(Ordering::Relaxed)) else {
        return error(&mut c, "404 Not Found");
    };
    *s.last.lock().unwrap() = Instant::now();
    s.open.fetch_add(1, Ordering::Relaxed);
    let _open = Open(&s);
    let range = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("range"))
        .and_then(|(_, v)| parse_range(v));
    match name.parse::<usize>() {
        Ok(i) => serve_part(&s, i, range, method == "HEAD", &mut c),
        Err(_) => {
            let total = s.edl.len() as u64;
            let Some((a, b)) = clamp(range, total) else { return error(&mut c, "416 Range Not Satisfiable") };
            header(&mut c, range.is_some(), a, b, total)?;
            if method != "HEAD" {
                c.write_all(&s.edl.as_bytes()[a as usize..=b as usize])?;
            }
            Ok(())
        }
    }
}

/// "bytes=5-" / "bytes=5-9"
fn parse_range(v: &str) -> Option<(u64, Option<u64>)> {
    let (a, b) = v.trim().strip_prefix("bytes=")?.split_once('-')?;
    Some((a.parse().ok()?, b.parse().ok()))
}

fn clamp(range: Option<(u64, Option<u64>)>, total: u64) -> Option<(u64, u64)> {
    let (a, b) = range.unwrap_or((0, None));
    let b = b.unwrap_or(u64::MAX).min(total.checked_sub(1)?);
    (a <= b).then_some((a, b))
}

fn error(c: &mut TcpStream, status: &str) -> std::io::Result<()> {
    write!(c, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

fn header(c: &mut TcpStream, partial: bool, a: u64, b: u64, total: u64) -> std::io::Result<()> {
    let (status, range) = if partial {
        ("206 Partial Content", format!("Content-Range: bytes {a}-{b}/{total}\r\n"))
    } else {
        ("200 OK", String::new())
    };
    write!(
        c,
        "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nAccept-Ranges: bytes\r\n{range}Content-Length: {}\r\nConnection: close\r\n\r\n",
        b - a + 1
    )
}

impl Session {
    /// Bereich holen; bei abgelaufenem Link einmal erneuern
    fn fetch(&self, i: usize, a: u64, b: u64) -> Result<(chunked::Body, u64), String> {
        for attempt in 0.. {
            let seen = self.refreshed.lock().unwrap().0;
            let source = self.parts.lock().unwrap().get(i).map(|p| p.source.clone()).ok_or("Unbekannte Spur")?;
            match source.range(a, b) {
                Ok(r) => return Ok(r),
                Err((_, true)) if attempt == 0 => self.refresh(seen)?,
                Err((msg, _)) => return Err(msg),
            }
        }
        unreachable!()
    }

    fn refresh(&self, seen: u64) -> Result<(), String> {
        // Sperre bleibt waehrend des Abrufs: Bild und Ton brauchen nur eine Erneuerung
        let mut r = self.refreshed.lock().unwrap();
        if r.0 != seen {
            return Ok(());
        }
        if r.1.is_some_and(|t| t.elapsed() < Duration::from_secs(20)) {
            return Err("Link wurde gerade erst erneuert".into());
        }
        r.1 = Some(Instant::now());
        let new = video::extract(&self.url, self.quality).map_err(|e| format!("{e:?}"))?;
        let same = new.streams.len() == self.info.streams.len()
            && new.streams.iter().zip(&self.info.streams).all(|(a, b)| (&a.kind, &a.ext, &a.label) == (&b.kind, &b.ext, &b.label));
        if !same {
            return Err("Andere Formate nach Link-Erneuerung".into());
        }
        let mut parts = self.parts.lock().unwrap();
        let urls = new.streams.iter().filter(|s| chunked::allowed(&s.url));
        for (p, s) in parts.iter_mut().zip(urls) {
            p.source = Arc::new(Source::new(&s.url, &new.user_agent));
        }
        r.0 += 1;
        Ok(())
    }

    fn total(&self, i: usize) -> Result<u64, String> {
        if let Some(t) = self.parts.lock().unwrap().get(i).ok_or("Unbekannte Spur")?.total {
            return Ok(t);
        }
        let (_, t) = self.fetch(i, 0, 0)?;
        self.parts.lock().unwrap()[i].total = Some(t);
        Ok(t)
    }
}

fn serve_part(s: &Session, i: usize, range: Option<(u64, Option<u64>)>, head: bool, c: &mut TcpStream) -> std::io::Result<()> {
    let total = match s.total(i) {
        Ok(t) => t,
        Err(e) => {
            crate::log_msg(&format!("Stream: {e}"));
            return error(c, "502 Bad Gateway");
        }
    };
    let Some((mut pos, end)) = clamp(range, total) else { return error(c, "416 Range Not Satisfiable") };
    header(c, range.is_some(), pos, end, total)?;
    if head {
        return Ok(());
    }
    let mut tries = 0;
    let mut buf = vec![0u8; 64 * 1024];
    while pos <= end {
        if s.closed.load(Ordering::Relaxed) {
            return Ok(());
        }
        let to = end.min(pos + CHUNK - 1);
        let before = pos;
        let mut err = None;
        match s.fetch(i, pos, to) {
            Ok((_, t)) if t != total => err = Some("Dateigröße hat sich geändert".to_string()),
            Ok((mut body, _)) => {
                while pos <= to {
                    let want = buf.len().min((to - pos + 1) as usize);
                    match body.read(&mut buf[..want]) {
                        Ok(0) => break,
                        Ok(n) => {
                            // blockiert, solange mpv genug Vorrat hat (oder pausiert ist)
                            c.write_all(&buf[..n])?;
                            pos += n as u64;
                            s.served.fetch_add(n as u64, Ordering::Relaxed);
                            *s.last.lock().unwrap() = Instant::now();
                        }
                        Err(e) => {
                            err = Some(e.to_string());
                            break;
                        }
                    }
                }
            }
            Err(e) => err = Some(e),
        }
        if pos > before {
            tries = 0;
        } else {
            tries += 1;
            if tries >= MAX_TRIES {
                crate::log_msg(&format!("Stream abgebrochen: {}", err.unwrap_or_default()));
                return Ok(());
            }
            std::thread::sleep(Duration::from_secs(tries as u64));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist() {
        let u = ["http://a/0".to_string(), "http://a/1".to_string()];
        assert_eq!(
            edl(&u, &[(0.0, Some(10.0)), (26.0, None)]),
            "# mpv EDL v0\n!no_chapters\n%10%http://a/0,0.000,10.000\n%10%http://a/0,26.000\n\
             !new_stream\n!no_chapters\n%10%http://a/1,0.000,10.000\n%10%http://a/1,26.000\n"
        );
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range(" bytes=5-"), Some((5, None)));
        assert_eq!(parse_range("bytes=5-9"), Some((5, Some(9))));
        assert_eq!(parse_range("bytes=-9"), None);
        assert_eq!(clamp(Some((5, None)), 10), Some((5, 9)));
        assert_eq!(clamp(Some((5, Some(99))), 10), Some((5, 9)));
        assert_eq!(clamp(Some((10, None)), 10), None);
        assert_eq!(clamp(None, 0), None);
    }
}
