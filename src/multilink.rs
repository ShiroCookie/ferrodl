//! Multilink: lokaler HTTP-CONNECT-Proxy, der neue Verbindungen reihum auf mehrere
//! Netzwerke (WLAN + Mobilfunk) verteilt. aria2 nutzt ihn nur fuer Downloads mit
//! mehreren Verbindungen (`all-proxy`, `proxy-method=tunnel`). Ein-/Ausschalten wirkt
//! sofort auf jede neue Verbindung.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Netz gilt als zu langsam, wenn es pro Verbindung weniger als diesen Anteil des besten Netzes schafft
const SLOW_RATIO: f64 = 0.25;
/// Messpunkte (je ~0,7 s), bevor entschieden wird (TCP-Anlauf abwarten)
const MIN_SAMPLES: u32 = 8;
/// erste Sperrzeit, verdoppelt sich bei jedem erneuten Durchfallen (max. 16 min)
const COOLDOWN_SECS: u64 = 60;

pub const PROXY_PORT: u16 = crate::aria2::RPC_PORT + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Default = 0,
    Wifi = 1,
    Cellular = 2,
    Other = 3,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Default => "Standard",
            Kind::Wifi => "WLAN",
            Kind::Cellular => "Mobil",
            Kind::Other => "Netz",
        }
    }
}

#[derive(Clone, Debug)]
pub enum Route {
    /// Android: Socket per android_setsocknetwork an dieses Netz binden
    #[allow(dead_code)]
    AndroidNet(u64),
    /// Desktop/Test: an diese lokale Quelladresse binden (Multi-WAN-Rechner)
    #[allow(dead_code)]
    BindAddr(std::net::IpAddr),
}

#[derive(Clone, Debug)]
pub struct NetPath {
    pub kind: Kind,
    pub route: Route,
}

pub struct Multilink {
    enabled: AtomicBool,
    paths: Mutex<Vec<NetPath>>,
    rr: AtomicUsize,
    /// empfangene Bytes je Kind (Index = Kind as usize)
    rx_bytes: [AtomicU64; 4],
    /// offene Tunnel je Kind
    conns: [AtomicUsize; 4],
    avoid_slow: AtomicBool,
    eval: Mutex<Eval>,
    /// empfangene Bytes je Download (gid aus dem Proxy-Benutzernamen) und Kind
    per_dl: Mutex<HashMap<String, Arc<[AtomicU64; 4]>>>,
    /// Downloads (gid), die nur ueber WLAN laufen duerfen
    wifi_only: Mutex<std::collections::HashSet<String>>,
    pub proxy_ok: bool,
    #[cfg(target_os = "android")]
    cell_request: Mutex<Option<jni::objects::GlobalRef>>,
}

static GLOBAL: OnceLock<Arc<Multilink>> = OnceLock::new();

/// Prozessweite Instanz (der Proxy-Port bleibt auch bei neu erzeugter Activity derselbe).
pub fn global() -> Arc<Multilink> {
    GLOBAL
        .get_or_init(|| {
            let listener = TcpListener::bind(("127.0.0.1", PROXY_PORT));
            let ml = Arc::new(Multilink {
                enabled: AtomicBool::new(false),
                paths: Mutex::new(Vec::new()),
                rr: AtomicUsize::new(0),
                rx_bytes: Default::default(),
                conns: Default::default(),
                avoid_slow: AtomicBool::new(true),
                eval: Mutex::new(Eval::new()),
                per_dl: Mutex::new(HashMap::new()),
                wifi_only: Mutex::new(Default::default()),
                proxy_ok: listener.is_ok(),
                #[cfg(target_os = "android")]
                cell_request: Mutex::new(None),
            });
            if let Ok(l) = listener {
                let ml2 = ml.clone();
                std::thread::spawn(move || {
                    for conn in l.incoming().flatten() {
                        let ml = ml2.clone();
                        std::thread::spawn(move || {
                            let _ = ml.handle(conn);
                        });
                    }
                });
            }
            ml
        })
        .clone()
}

impl Multilink {
    pub fn proxy_url(&self) -> Option<String> {
        self.proxy_ok.then(|| format!("http://127.0.0.1:{PROXY_PORT}"))
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        #[cfg(target_os = "android")]
        android::keep_cellular(self, on);
        self.refresh();
    }

    /// Verfuegbare Netze neu ermitteln.
    pub fn refresh(&self) {
        let paths = discover();
        *self.paths.lock().unwrap() = paths;
    }

    pub fn paths(&self) -> Vec<NetPath> {
        self.paths.lock().unwrap().clone()
    }

    pub fn set_avoid_slow(&self, on: bool) {
        self.avoid_slow.store(on, Ordering::Relaxed);
        if !on {
            let mut e = self.eval.lock().unwrap();
            e.blocked = None;
            e.reset();
        }
    }

    /// Netz, das gerade wegen Langsamkeit gemieden wird, und Sekunden bis zum naechsten Test
    pub fn blocked(&self) -> Option<(Kind, u64)> {
        self.eval
            .lock()
            .unwrap()
            .blocked
            .map(|(k, until)| (k, until.saturating_duration_since(Instant::now()).as_secs()))
    }

    /// Wird regelmaessig (~0,7 s) vom Manager aufgerufen. Liefert `true`, wenn sich die
    /// Verteilung geaendert hat und laufende Downloads neu verbunden werden sollten.
    pub fn evaluate(&self) -> bool {
        let now = self.rx_counters();
        let conns: [usize; 4] = std::array::from_fn(|i| self.conns[i].load(Ordering::Relaxed));
        let mut e = self.eval.lock().unwrap();
        let dt = e.at.elapsed().as_secs_f64().max(0.05);
        let rates: [f64; 4] = std::array::from_fn(|i| (now[i] - e.last[i]) as f64 / dt);
        e.last = now;
        e.at = Instant::now();

        // Sperre abgelaufen -> Netz erneut testen
        if let Some((_, until)) = e.blocked {
            if Instant::now() >= until {
                e.blocked = None;
                e.reset();
                return true;
            }
            return false;
        }
        if !self.enabled() || !self.avoid_slow.load(Ordering::Relaxed) {
            e.reset();
            return false;
        }
        // nur echte Netze vergleichen (nicht "Standard"), und nur wenn mind. 2 gleichzeitig laden
        let active: Vec<usize> = (1..4).filter(|&k| conns[k] > 0).collect();
        if active.len() < 2 {
            e.reset();
            return false;
        }
        for &k in &active {
            let per_conn = rates[k] / conns[k] as f64;
            e.ewma[k] = if e.samples == 0 { per_conn } else { 0.7 * e.ewma[k] + 0.3 * per_conn };
        }
        e.samples += 1;
        e.since_retest += 1;
        if e.since_retest > 60 {
            e.strikes = 0; // lange genug gut gelaufen
        }
        if e.samples < MIN_SAMPLES {
            return false;
        }
        let best = active.iter().map(|&k| e.ewma[k]).fold(0.0, f64::max);
        let slow = active.iter().copied().find(|&k| e.ewma[k] < best * SLOW_RATIO);
        if let Some(k) = slow {
            let secs = (COOLDOWN_SECS << e.strikes.min(4)).min(960);
            e.strikes += 1;
            e.since_retest = 0;
            let kind = [Kind::Default, Kind::Wifi, Kind::Cellular, Kind::Other][k];
            e.blocked = Some((kind, Instant::now() + Duration::from_secs(secs)));
            e.reset();
            return true;
        }
        false
    }

    /// Bytes je Kind, die ueber den Proxy fuer diesen Download geflossen sind
    pub fn per_download(&self, gid: &str) -> Option<[u64; 4]> {
        let m = self.per_dl.lock().unwrap();
        m.get(gid).map(|c| std::array::from_fn(|i| c[i].load(Ordering::Relaxed)))
    }

    pub fn forget(&self, gid: &str) {
        self.per_dl.lock().unwrap().remove(gid);
    }

    pub fn rx_counters(&self) -> [u64; 4] {
        std::array::from_fn(|i| self.rx_bytes[i].load(Ordering::Relaxed))
    }

    pub fn set_wifi_only(&self, gid: &str, on: bool) {
        let mut w = self.wifi_only.lock().unwrap();
        if on {
            w.insert(gid.to_string());
        } else {
            w.remove(gid);
        }
    }

    /// Aktueller Netzstatus (nach `refresh`)
    pub fn net_state(&self) -> NetState {
        let paths = self.paths.lock().unwrap();
        if paths.is_empty() && !net_simulated() {
            // Desktop ohne Netz-Simulation: kein Wissen ueber Netze -> als vorhanden annehmen
            return NetState { available: true, wifi: true };
        }
        NetState {
            available: !paths.is_empty(),
            wifi: paths.iter().any(|p| p.kind == Kind::Wifi),
        }
    }

    fn pick(&self, tag: Option<&str>) -> Option<NetPath> {
        // "Nur WLAN": fest ans WLAN binden, unabhaengig vom Multilink-Schalter
        if tag.is_some_and(|t| self.wifi_only.lock().unwrap().contains(t)) {
            return self.paths.lock().unwrap().iter().find(|p| p.kind == Kind::Wifi).cloned();
        }
        if !self.enabled() {
            return None;
        }
        let paths = self.paths.lock().unwrap();
        if paths.len() < 2 {
            return None;
        }
        let blocked = self.eval.lock().unwrap().blocked.map(|(k, _)| k);
        let usable: Vec<&NetPath> = paths.iter().filter(|p| Some(p.kind) != blocked).collect();
        if usable.is_empty() {
            return None;
        }
        let i = self.rr.fetch_add(1, Ordering::Relaxed) % usable.len();
        Some(usable[i].clone())
    }

    fn handle(&self, mut client: TcpStream) -> std::io::Result<()> {
        client.set_read_timeout(Some(Duration::from_secs(30)))?;
        let mut reader = BufReader::new(client.try_clone()?);
        let mut first = String::new();
        reader.read_line(&mut first)?;
        let mut tag: Option<String> = None;
        loop {
            let mut l = String::new();
            if reader.read_line(&mut l)? == 0 || l == "\r\n" || l == "\n" {
                break;
            }
            // aria2 schickt die gid des Downloads als Proxy-Benutzername (all-proxy-user)
            if let Some((k, v)) = l.split_once(':') {
                if k.trim().eq_ignore_ascii_case("proxy-authorization") {
                    tag = v
                        .trim()
                        .strip_prefix("Basic ")
                        .and_then(base64_decode)
                        .and_then(|d| String::from_utf8(d).ok())
                        .and_then(|up| up.split(':').next().map(str::to_owned))
                        .filter(|u| !u.is_empty());
                }
            }
        }
        let mut parts = first.split_whitespace();
        let (Some("CONNECT"), Some(target)) = (parts.next(), parts.next()) else {
            client.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")?;
            return Ok(());
        };
        let target = target.to_string();

        let path = self.pick(tag.as_deref());
        let mut kind = Kind::Default;
        let upstream = match &path {
            Some(p) => match connect_via(&target, &p.route) {
                Ok(s) => {
                    kind = p.kind;
                    Ok(s)
                }
                // Netz gerade nicht nutzbar -> normal verbinden statt abzubrechen
                Err(_) => connect_default(&target),
            },
            None => connect_default(&target),
        };
        let upstream = match upstream {
            Ok(s) => s,
            Err(e) => {
                let _ = write!(client, "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nX-Error: {e}\r\n\r\n");
                return Ok(());
            }
        };
        client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
        client.set_read_timeout(None)?;
        if path.is_none() {
            kind = Kind::Default;
        }

        self.conns[kind as usize].fetch_add(1, Ordering::Relaxed);
        struct Dec<'a>(&'a AtomicUsize);
        impl Drop for Dec<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
        let _dec = Dec(&self.conns[kind as usize]);

        // Daten, die evtl. schon im BufReader stecken, weiterreichen
        let buffered = reader.buffer().to_vec();
        let mut up_w = upstream.try_clone()?;
        if !buffered.is_empty() {
            up_w.write_all(&buffered)?;
        }
        // Client -> Server
        let mut cl_r = client.try_clone()?;
        let t = std::thread::spawn(move || {
            let _ = std::io::copy(&mut cl_r, &mut up_w);
            let _ = up_w.shutdown(Shutdown::Write);
        });
        let dl_counter = tag.map(|t| self.per_dl.lock().unwrap().entry(t).or_default().clone());
        // Server -> Client (Download-Richtung, wird gezaehlt)
        let mut up_r = upstream;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match up_r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            self.rx_bytes[kind as usize].fetch_add(n as u64, Ordering::Relaxed);
            if let Some(c) = &dl_counter {
                c[kind as usize].fetch_add(n as u64, Ordering::Relaxed);
            }
            if client.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = client.shutdown(Shutdown::Both);
        let _ = up_r.shutdown(Shutdown::Both);
        let _ = t.join();
        Ok(())
    }
}

fn connect_default(target: &str) -> std::io::Result<TcpStream> {
    let mut last = std::io::Error::other("keine Adresse");
    for addr in target.to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(20)) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn connect_via(target: &str, route: &Route) -> std::io::Result<TcpStream> {
    use socket2::{Domain, Socket, Type};
    let addrs: Vec<SocketAddr> = match route {
        #[cfg(target_os = "android")]
        Route::AndroidNet(h) => android::resolve(*h, target)?,
        _ => target.to_socket_addrs()?.collect(),
    };
    let mut last = std::io::Error::other("keine Adresse");
    for addr in addrs {
        let sock = Socket::new(Domain::for_address(addr), Type::STREAM, None)?;
        match route {
            #[cfg(target_os = "android")]
            Route::AndroidNet(h) => android::bind_socket(*h, &sock)?,
            Route::BindAddr(ip) => {
                if ip.is_ipv4() != addr.is_ipv4() {
                    continue;
                }
                sock.bind(&SocketAddr::new(*ip, 0).into())?;
            }
            #[allow(unreachable_patterns)]
            _ => {}
        }
        match sock.connect_timeout(&addr.into(), Duration::from_secs(20)) {
            Ok(()) => return Ok(sock.into()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.trim().bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn b64() {
        assert_eq!(super::base64_decode("YWJjZDEyMzQ6eA==").unwrap(), b"abcd1234:x");
    }
}

struct Eval {
    last: [u64; 4],
    at: Instant,
    /// gleitender Mittelwert: Bytes/s pro Verbindung je Kind
    ewma: [f64; 4],
    samples: u32,
    since_retest: u32,
    strikes: u32,
    blocked: Option<(Kind, Instant)>,
}

impl Eval {
    fn new() -> Self {
        Eval { last: [0; 4], at: Instant::now(), ewma: [0.0; 4], samples: 0, since_retest: 0, strikes: 0, blocked: None }
    }
    fn reset(&mut self) {
        self.ewma = [0.0; 4];
        self.samples = 0;
    }
}

// ------------------------------------------------------------------ Netze finden

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NetState {
    /// irgendein Netz mit Internet
    pub available: bool,
    pub wifi: bool,
}

#[cfg(target_os = "android")]
fn net_simulated() -> bool {
    true // Android kennt die echten Netze
}

#[cfg(not(target_os = "android"))]
fn net_simulated() -> bool {
    std::env::var_os("FERRODL_BIND_ADDRS").is_some() || std::env::var_os("FERRODL_FAKE_NET_FILE").is_some()
}

#[cfg(not(target_os = "android"))]
fn discover() -> Vec<NetPath> {
    // Desktop: optional mehrere Quelladressen, z.B. FERRODL_BIND_ADDRS=192.168.1.5,10.0.0.7
    // Test: FERRODL_FAKE_NET_FILE zeigt auf eine Datei mit z.B. "wifi,cell", "cell" oder "none"
    let fake = std::env::var_os("FERRODL_FAKE_NET_FILE").map(|f| std::fs::read_to_string(f).unwrap_or_default());
    std::env::var("FERRODL_BIND_ADDRS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .enumerate()
        .map(|(i, ip)| NetPath {
            kind: if i == 0 { Kind::Wifi } else { Kind::Cellular },
            route: Route::BindAddr(ip),
        })
        .filter(|p| match &fake {
            None => true,
            Some(f) => f.contains(if p.kind == Kind::Wifi { "wifi" } else { "cell" }),
        })
        .collect()
}

#[cfg(target_os = "android")]
fn discover() -> Vec<NetPath> {
    android::networks().unwrap_or_default()
}

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use jni::objects::{JObject, JObjectArray, JValue};
    use jni::JNIEnv;

    // NDK (libandroid.so, API 23+)
    #[link(name = "android")]
    extern "C" {
        fn android_setsocknetwork(network: u64, fd: libc::c_int) -> libc::c_int;
        fn android_getaddrinfofornetwork(
            network: u64,
            node: *const libc::c_char,
            service: *const libc::c_char,
            hints: *const libc::addrinfo,
            res: *mut *mut libc::addrinfo,
        ) -> libc::c_int;
    }

    const TRANSPORT_CELLULAR: i32 = 0;
    const TRANSPORT_WIFI: i32 = 1;
    const TRANSPORT_VPN: i32 = 4;
    const CAP_INTERNET: i32 = 12;

    pub fn bind_socket(net: u64, sock: &socket2::Socket) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        if unsafe { android_setsocknetwork(net, sock.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// DNS-Aufloesung ueber das gewuenschte Netz (Mobilfunk hat eigene DNS-Server).
    pub fn resolve(net: u64, target: &str) -> std::io::Result<Vec<SocketAddr>> {
        use std::ffi::CString;
        let (host, port) = target
            .rsplit_once(':')
            .ok_or_else(|| std::io::Error::other("Ziel ohne Port"))?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let port: u16 = port.parse().map_err(|_| std::io::Error::other("Port"))?;
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        let c_host = CString::new(host).map_err(|_| std::io::Error::other("Host"))?;
        let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
        hints.ai_socktype = libc::SOCK_STREAM;
        let mut res: *mut libc::addrinfo = std::ptr::null_mut();
        let rc = unsafe { android_getaddrinfofornetwork(net, c_host.as_ptr(), std::ptr::null(), &hints, &mut res) };
        if rc != 0 {
            return Err(std::io::Error::other(format!("DNS-Fehler {rc} fuer {host}")));
        }
        let mut out = Vec::new();
        let mut p = res;
        while !p.is_null() {
            let ai = unsafe { &*p };
            unsafe {
                if ai.ai_family == libc::AF_INET {
                    let sa = &*(ai.ai_addr as *const libc::sockaddr_in);
                    let ip = std::net::Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr));
                    out.push(SocketAddr::new(ip.into(), port));
                } else if ai.ai_family == libc::AF_INET6 {
                    let sa = &*(ai.ai_addr as *const libc::sockaddr_in6);
                    let ip = std::net::Ipv6Addr::from(sa.sin6_addr.s6_addr);
                    out.push(SocketAddr::new(ip.into(), port));
                }
            }
            p = ai.ai_next;
        }
        unsafe { libc::freeaddrinfo(res) };
        Ok(out)
    }

    fn with_env<T>(f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>) -> Option<T> {
        let ctx = ndk_context::android_context();
        let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }.ok()?;
        let mut env = vm.attach_current_thread().ok()?;
        let activity = unsafe { JObject::from_raw(ctx.context().cast()) };
        let svc = env.new_string("connectivity").ok()?;
        let cm = env
            .call_method(&activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[(&svc).into()])
            .and_then(|v| v.l());
        let r = match cm {
            Ok(cm) => f(&mut env, &cm),
            Err(e) => Err(e),
        };
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        r.ok()
    }

    /// Alle Netze mit Internet (ohne VPN), WLAN zuerst.
    pub fn networks() -> Option<Vec<NetPath>> {
        with_env(|env, cm| {
            let arr: JObjectArray = env.call_method(cm, "getAllNetworks", "()[Landroid/net/Network;", &[])?.l()?.into();
            let mut out = Vec::new();
            for i in 0..env.get_array_length(&arr)? {
                let net = env.get_object_array_element(&arr, i)?;
                let caps = env
                    .call_method(
                        cm,
                        "getNetworkCapabilities",
                        "(Landroid/net/Network;)Landroid/net/NetworkCapabilities;",
                        &[(&net).into()],
                    )?
                    .l()?;
                if caps.is_null() {
                    continue;
                }
                let mut has = |m: &str, v: i32| -> jni::errors::Result<bool> {
                    env.call_method(&caps, m, "(I)Z", &[JValue::Int(v)])?.z()
                };
                if !has("hasCapability", CAP_INTERNET)? || has("hasTransport", TRANSPORT_VPN)? {
                    continue;
                }
                let kind = if has("hasTransport", TRANSPORT_WIFI)? {
                    Kind::Wifi
                } else if has("hasTransport", TRANSPORT_CELLULAR)? {
                    Kind::Cellular
                } else {
                    Kind::Other
                };
                let handle = env.call_method(&net, "getNetworkHandle", "()J", &[])?.j()? as u64;
                out.push(NetPath { kind, route: Route::AndroidNet(handle) });
            }
            out.sort_by_key(|p| p.kind as u8);
            Ok(out)
        })
    }

    /// Android schaltet Mobilfunk ab, sobald WLAN da ist. Eine offene NetworkRequest
    /// haelt ihn aktiv (benoetigt CHANGE_NETWORK_STATE).
    pub fn keep_cellular(ml: &Multilink, on: bool) {
        let mut slot = ml.cell_request.lock().unwrap();
        if on && slot.is_none() {
            *slot = with_env(|env, cm| {
                let b = env.new_object("android/net/NetworkRequest$Builder", "()V", &[])?;
                env.call_method(&b, "addCapability", "(I)Landroid/net/NetworkRequest$Builder;", &[JValue::Int(CAP_INTERNET)])?;
                env.call_method(&b, "addTransportType", "(I)Landroid/net/NetworkRequest$Builder;", &[JValue::Int(TRANSPORT_CELLULAR)])?;
                let req = env.call_method(&b, "build", "()Landroid/net/NetworkRequest;", &[])?.l()?;
                let cb = env.new_object("android/net/ConnectivityManager$NetworkCallback", "()V", &[])?;
                env.call_method(
                    cm,
                    "requestNetwork",
                    "(Landroid/net/NetworkRequest;Landroid/net/ConnectivityManager$NetworkCallback;)V",
                    &[(&req).into(), (&cb).into()],
                )?;
                env.new_global_ref(cb)
            });
            // Mobilfunk braucht einen Moment zum Hochfahren
            std::thread::sleep(Duration::from_millis(1500));
        } else if !on {
            if let Some(cb) = slot.take() {
                with_env(|env, cm| {
                    env.call_method(
                        cm,
                        "unregisterNetworkCallback",
                        "(Landroid/net/ConnectivityManager$NetworkCallback;)V",
                        &[cb.as_obj().into()],
                    )
                    .map(|_| ())
                });
            }
        }
    }
}
