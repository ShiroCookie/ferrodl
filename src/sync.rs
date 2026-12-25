//! Eintraege fuer Sync und Statistik. Jeder Eintrag hat Art, Schluessel, Zeit und JSON-Inhalt,
//! genau wie im Protokoll des Hyperbolic-Sync-Servers (dort sync-server/PROTOKOLL.md). Die
//! Ablage gibt es auch ohne Server: Daraus rechnet die Statistikseite.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// Statistik: Diese Eintraege schickt nur das Geraet, von dem sie stammen
pub const STATS_KINDS: [&str; 4] = ["download", "sponsor", "stream", "totals"];

const MAX_ANSWER: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// Zeitpunkt der Aenderung (Unix, Millisekunden)
    pub updated: i64,
    /// null = geloescht
    pub data: Value,
    /// noch nicht gesendet
    pub unsent: bool,
    /// auf diesem Geraet entstanden
    pub own: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    /// leer = kein Sync
    pub url: String,
    pub key: String,
    pub device: String,
    since: i64,
    joined: bool,
    /// Datenbank des Servers ersetzt: nach dem Holen alles Eigene mit seiner Zeit anbieten
    rejoin: bool,
    /// letzter erfolgreicher Abgleich (Unix-Sekunden)
    pub last: u64,
    records: BTreeMap<String, BTreeMap<String, Entry>>,
}

/// Was ein Abgleich braucht (laeuft in einem eigenen Thread)
pub struct Request {
    url: String,
    key: String,
    device: String,
    since: i64,
    changes: Vec<Change>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub kind: String,
    pub key: String,
    pub updated: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Reply {
    seq: i64,
    more: bool,
    reset: bool,
    changes: Vec<Change>,
    error: String,
}

#[derive(Debug, Default)]
pub struct Answer {
    /// mindestens eine Seite ist da, die eigenen Aenderungen sind also angekommen
    begun: bool,
    seq: i64,
    reset: bool,
    sent: Vec<Change>,
    changes: Vec<Change>,
}

impl Answer {
    /// Naechste Anfrage; die eigenen Aenderungen gehen nur mit der ersten hinaus
    fn body(&self, device: &str, name: &str) -> Value {
        let changes: &[Change] = if self.begun { &[] } else { &self.sent };
        json!({ "device": device, "name": name, "app": app_version(), "since": self.seq, "changes": changes })
    }

    /// Eine Seite dazunehmen; `true`: das war die letzte
    fn add(&mut self, p: Reply) -> bool {
        self.changes.extend(p.changes);
        (self.begun, self.seq, self.reset) = (true, p.seq, p.reset);
        p.reset || !p.more
    }
}

/// Unix-Zeit in Millisekunden
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub(crate) fn num(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.0)
}

pub(crate) fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

/// Beim Beitreten: ist der eigene Stand zu einem Video weiter? "gesehen" schlaegt "angefangen".
fn further(own: &Value, other: &Value) -> bool {
    let seen = |v: &Value| v["watched"] == true;
    !own.is_null() && !seen(other) && (seen(own) || num(own, "at") > num(other, "at"))
}

impl Store {
    pub fn get(&self, kind: &str, key: &str) -> Option<&Value> {
        self.records.get(kind)?.get(key).map(|e| &e.data).filter(|d| !d.is_null())
    }

    /// `key` wie in subs.rs (YouTube-ID oder Adresse)
    pub fn is_watched(&self, key: &str) -> bool {
        self.get("video", &crate::subs::url_of(key)).is_some_and(|d| d["watched"] == true)
    }

    pub fn all(&self, kind: &str) -> impl Iterator<Item = (&String, &Entry)> {
        self.records.get(kind).into_iter().flatten().filter(|(_, e)| !e.data.is_null())
    }

    /// Eigene Aenderung (`null` = loeschen); `false`, wenn sich nichts geaendert hat
    pub fn set(&mut self, kind: &str, key: &str, data: Value, now: i64) -> bool {
        let list = self.records.entry(kind.into()).or_default();
        let old = list.get(key);
        if old.map_or(data.is_null(), |o| o.data == data) {
            return false;
        }
        if data.is_null() && !self.joined && !self.rejoin {
            // kein Server weiss davon: spurlos weg
            return list.remove(key).is_some();
        }
        let updated = now.max(old.map_or(0, |o| o.updated + 1));
        list.insert(key.into(), Entry { updated, data, unsent: true, own: true });
        true
    }

    /// Bestand von vor der Ablage uebernehmen, ohne spaeter etwas zu ueberschreiben
    pub fn seed(&mut self, kind: &str, key: &str, data: Value) {
        self.records.entry(kind.into()).or_default().entry(key.into()).or_insert(Entry { updated: 1, data, unsent: true, own: true });
    }

    pub fn has_unsent(&self) -> bool {
        self.records.values().flat_map(|l| l.values()).any(|e| e.unsent)
    }

    pub fn joined(&self) -> bool {
        self.joined
    }

    pub fn connect(&mut self, url: String, key: String) {
        (self.url, self.key, self.since, self.joined, self.rejoin, self.last) = (url, key, 0, false, false, 0);
    }

    /// Trennen; die Daten bleiben auf dem Geraet
    pub fn disconnect(&mut self) {
        self.connect(String::new(), String::new());
        for l in self.records.values_mut() {
            l.retain(|_, e| !e.data.is_null());
        }
    }

    pub fn request(&self) -> Request {
        let changes = if self.joined { self.unsent() } else { Vec::new() };
        Request { url: self.url.clone(), key: self.key.clone(), device: self.device.clone(), since: self.since, changes }
    }

    fn unsent(&self) -> Vec<Change> {
        let mut out = Vec::new();
        for (kind, l) in &self.records {
            for (key, e) in l.iter().filter(|(_, e)| e.unsent) {
                out.push(Change { kind: kind.clone(), key: key.clone(), updated: e.updated, device: String::new(), data: e.data.clone() });
            }
        }
        out
    }

    /// Antwort einarbeiten. Rueckgabe: was sich dadurch auf diesem Geraet aendert
    pub fn finish(&mut self, a: Answer, now: i64) -> Vec<Change> {
        if a.reset {
            // Datenbank geloescht oder aus einer Sicherung: neu anfangen
            (self.rejoin, self.since, self.joined) = (self.rejoin || self.joined, 0, false);
            return Vec::new();
        }
        let joining = !self.joined;
        for s in &a.sent {
            // inzwischen wieder geaendert? Dann noch einmal senden
            if let Some(e) = self.records.get_mut(&s.kind).and_then(|l| l.get_mut(&s.key)).filter(|e| e.updated == s.updated) {
                e.unsent = false;
            }
        }
        // fremde Statistik schickt nur das Geraet, von dem sie stammt
        let ours = |kind: &str, e: &Entry| e.own || !STATS_KINDS.contains(&kind);
        let rejoining = joining && self.rejoin;
        if rejoining {
            // mit der bisherigen Zeit, auch Loeschungen: sonst gewaenne eine aeltere Sicherung
            for (kind, l) in &mut self.records {
                l.values_mut().for_each(|e| e.unsent |= ours(kind, e));
            }
        } else if joining {
            // alles, was der Server nicht hat, kommt als "sehr alt" dazu
            for (kind, l) in &mut self.records {
                l.retain(|_, e| !e.data.is_null());
                for e in l.values_mut() {
                    (e.updated, e.unsent) = (1, ours(kind, e));
                }
            }
        }
        let mut applied = Vec::new();
        for c in a.changes {
            let list = self.records.entry(c.kind.clone()).or_default();
            if let Some(e) = list.get_mut(&c.key) {
                if joining && !rejoining && c.kind == "video" && further(&e.data, &c.data) {
                    e.updated = now.max(c.updated + 1);
                    continue;
                }
                if (!joining || rejoining) && e.unsent && e.updated > c.updated {
                    continue;
                }
            }
            let own = c.device == self.device;
            let old = list.insert(c.key.clone(), Entry { updated: c.updated, data: c.data.clone(), unsent: false, own });
            if old.map_or(!c.data.is_null(), |o| o.data != c.data) {
                applied.push(c);
            }
        }
        self.since = a.seq;
        (self.joined, self.rejoin) = (true, false);
        applied
    }
}

/// Adresse und Schluessel pruefen. `address` darf auch ein Kopplungstext sein:
/// "https://server/#key=…"
pub fn parse_address(address: &str, key: &str) -> Result<(String, String), String> {
    let (addr, frag) = address.trim().split_once('#').unwrap_or((address.trim(), ""));
    let from_frag = frag.split('&').find_map(|p| p.strip_prefix("key=")).map(crate::probe::percent_decode);
    let key = from_frag.unwrap_or_else(|| key.trim().to_string());
    let addr = addr.trim_end_matches('/').trim_end_matches("/api/sync").trim_end_matches('/');
    let url = match addr.split_once("://") {
        Some(("http" | "https", _)) => addr.to_string(),
        Some(_) => return Err("Die Adresse muss mit http:// oder https:// anfangen.".into()),
        None => {
            // ohne Angabe: im eigenen Netz http, sonst https
            let host = addr.split(['/', ':']).next().unwrap_or("");
            let local = host.parse::<std::net::Ipv4Addr>().is_ok() || !host.contains('.') || host.ends_with(".local");
            format!("{}://{addr}", if local { "http" } else { "https" })
        }
    };
    if url.ends_with("://") || url.contains(char::is_whitespace) {
        return Err("Bitte die Adresse des Sync-Servers eingeben.".into());
    }
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Bitte den Zugangsschlüssel des Sync-Servers eingeben.".into());
    }
    Ok((url, key))
}

/// Im stillen Betrieb legt der Server bei falschem Schluessel ohne Antwort auf; hinter einem
/// Proxy wird daraus ein 502.
fn no_answer(why: &str) -> String {
    format!("Der Server antwortet nicht. Läuft er, und stimmen Adresse und Zugangsschlüssel? ({why})")
}

/// Senden und alles Neue holen (blockiert: Netzwerk)
pub fn run(r: Request, name: &str) -> Result<Answer, String> {
    let mut out = Answer { seq: r.since, sent: r.changes, ..Default::default() };
    loop {
        let body = out.body(&r.device, name);
        let res = ureq::post(format!("{}/api/sync", r.url))
            .config()
            .timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            // sonst ginge der Schluessel unter Umstaenden an einen anderen Server
            .max_redirects(0)
            .max_redirects_will_error(false)
            .build()
            .header("Authorization", format!("Bearer {}", r.key))
            .send_json(&body)
            .map_err(|e| no_answer(&e.to_string()))?;
        let status = res.status().as_u16();
        if (300..400).contains(&status) {
            return Err("Der Server leitet auf eine andere Adresse um. Bitte die endgültige Adresse eintragen (meist https://).".into());
        }
        let text = res.into_body().into_with_config().limit(MAX_ANSWER).read_to_string().map_err(|e| format!("Antwort unvollständig: {e}"))?;
        let reply = serde_json::from_str::<Reply>(&text);
        match (status, reply) {
            (200, Ok(p)) => {
                if out.add(p) {
                    return Ok(out);
                }
            }
            (401, _) => return Err("Der Zugangsschlüssel ist falsch.".into()),
            (_, Ok(p)) if !p.error.is_empty() => return Err(format!("Sync-Server: {}", p.error)),
            (502..=504, _) => return Err(no_answer(&format!("HTTP {status}"))),
            _ => return Err(format!("Unter dieser Adresse antwortet kein Hyperbolic-Sync-Server (HTTP {status}).")),
        }
    }
}

/// "FerroDL 0.8.1 (4e09d8a)"; die Klammer (kurzer Commit) gibt es nur bei Builds in GitHub Actions
pub fn app_version() -> String {
    let build = option_env!("GITHUB_SHA").and_then(|s| s.get(..7)).map(|s| format!(" ({s})")).unwrap_or_default();
    format!("FerroDL {}{build}", env!("CARGO_PKG_VERSION"))
}

pub fn new_device() -> String {
    use ring::rand::SecureRandom;
    let mut b = [0u8; 16];
    if ring::rand::SystemRandom::new().fill(&mut b).is_err() {
        return format!("ferrodl-{}", now_ms());
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Ein Abgleich ohne Netz fuer die gemeinsamen Testfaelle
#[cfg(test)]
pub struct Exchange {
    device: String,
    out: Answer,
}

#[cfg(test)]
impl Exchange {
    pub fn new(r: Request) -> Exchange {
        Exchange { device: r.device, out: Answer { seq: r.since, sent: r.changes, ..Default::default() } }
    }

    pub fn body(&self) -> Value {
        self.out.body(&self.device, "Test")
    }

    /// `Ok`: das war die letzte Seite
    pub fn page(mut self, reply: &Value) -> Result<Answer, Exchange> {
        if self.out.add(serde_json::from_value(reply.clone()).unwrap()) { Ok(self.out) } else { Err(self) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(kind: &str, key: &str, updated: i64, data: Value) -> Change {
        Change { kind: kind.into(), key: key.into(), updated, device: "pc".into(), data }
    }

    fn joined() -> Store {
        let mut s = Store { device: "ich".into(), ..Default::default() };
        s.connect("http://x".into(), "k".into());
        s.finish(Answer { seq: 1, ..Default::default() }, 10);
        s
    }

    /// Gegen einen laufenden Server: FERRODL_SYNC_LINK="http://…/#key=…" cargo test -- --ignored sync_live
    #[test]
    #[ignore]
    fn sync_live() {
        crate::install_tls_provider();
        let (url, key) = parse_address(&std::env::var("FERRODL_SYNC_LINK").unwrap(), "").unwrap();
        let mut s = Store { device: new_device(), ..Default::default() };
        s.set("later", "https://example.com/v", json!({"url": "https://example.com/v"}), now_ms());
        s.connect(url.clone(), key);
        for _ in 0..2 {
            let a = run(s.request(), "Test").unwrap();
            s.finish(a, now_ms());
        }
        assert!(s.joined() && !s.has_unsent());
        // FERRODL_SYNC_RESTORE: Befehl, der eine Sicherung von vor diesem Eintrag einspielt
        // (nur mit leerer Datenbank: sonst gibt es nichts Neues zu senden)
        if let Ok(cmd) = std::env::var("FERRODL_SYNC_RESTORE") {
            let sh = |step: &str| assert!(std::process::Command::new("sh").args(["-c", &cmd, "sh", step]).status().unwrap().success());
            let go = |s: &mut Store| s.finish(run(s.request(), "Test").unwrap(), now_ms());
            sh("sichern");
            s.set("later", "https://example.com/neu", json!({"url": "https://example.com/neu"}), now_ms());
            s.set("later", "https://example.com/v", Value::Null, now_ms());
            go(&mut s);
            sh("einspielen");
            go(&mut s);
            assert!(!s.joined(), "Server verlangt keinen Neuanfang");
            go(&mut s);
            go(&mut s);
            let mut other = Store { device: new_device(), ..Default::default() };
            other.connect(url.clone(), s.key.clone());
            go(&mut other);
            let keys: Vec<_> = other.all("later").map(|(k, _)| k.as_str()).collect();
            assert_eq!(keys, ["https://example.com/neu"]);
            eprintln!("Sicherung: neuer Eintrag und Löschung sind zurück");
        }
        s.connect(url, "falscher-schluessel".into());
        let e = run(s.request(), "Test").unwrap_err();
        eprintln!("{e}");
        assert!(e.contains("Zugangsschlüssel"));
    }

    /// Grosse Antworten in Teilen, dazu ein eingeschraenkter Schluessel (FERRODL_SYNC_LIMITED)
    #[test]
    #[ignore]
    fn sync_live_limits() {
        crate::install_tls_provider();
        let (url, key) = parse_address(&std::env::var("FERRODL_SYNC_LINK").unwrap(), "").unwrap();
        let store = |key: &str| {
            let mut s = Store { device: new_device(), ..Default::default() };
            s.connect(url.clone(), key.into());
            s
        };
        let go = |s: &mut Store| s.finish(run(s.request(), "Test").unwrap(), now_ms());
        let mut pc = store(&key);
        go(&mut pc);
        for part in 0..3 {
            for i in 0..60 {
                pc.set("later", &format!("https://example.com/{part}/{i}"), json!({ "title": "x".repeat(50_000) }), now_ms());
            }
            go(&mut pc);
            assert!(!pc.has_unsent());
        }
        let mut new = store(&key);
        let answer = Exchange::new(new.request()).body();
        let first: Value = ureq::post(format!("{url}/api/sync")).header("Authorization", format!("Bearer {key}"))
            .send_json(&answer).unwrap().into_body().into_with_config().limit(MAX_ANSWER).read_json().unwrap();
        let count = first["changes"].as_array().unwrap().len();
        assert!(first["more"] == true && count < 180);
        go(&mut new);
        assert_eq!(new.all("later").count(), 180);
        eprintln!("{count} von 180 Einträgen im ersten Teil, am Ende alle da");
        let limited = std::env::var("FERRODL_SYNC_LIMITED").unwrap();
        pc.connect(url.clone(), limited.clone());
        eprintln!("{}", run(pc.request(), "Test").unwrap_err());
        // ein neues Geraet darf mit demselben Schluessel
        go(&mut store(&limited));
    }

    #[test]
    fn addresses() {
        let p = |a: &str, k: &str| parse_address(a, k).map(|(u, k)| format!("{u} {k}"));
        assert_eq!(p("https://a.de/#key=ab%2Bc%25", "").unwrap(), "https://a.de ab+c%");
        // Beispiel aus dem Protokoll
        assert_eq!(p("http://127.0.0.1:8397/#key=test%2Bkey%2F1%26x%259", "").unwrap(), "http://127.0.0.1:8397 test+key/1&x%9");
        assert_eq!(p(" 192.168.1.5:8080/ ", " k ").unwrap(), "http://192.168.1.5:8080 k");
        assert_eq!(p("sync.a.de/x/api/sync", "k").unwrap(), "https://sync.a.de/x k");
        assert_eq!(p("nas:8080", "k").unwrap(), "http://nas:8080 k");
        assert!(p("ftp://a", "k").is_err() && p("", "k").is_err() && p("a.de", "").is_err() && p("a.de", "ö").is_err());
    }

    #[test]
    fn joining_overwrites_nothing() {
        let mut s = Store { device: "ich".into(), ..Default::default() };
        s.seed("sub", "A", json!({"name": "a"}));
        s.set("sub", "B", json!({"name": "handy"}), 500);
        s.set("video", "1", json!({"watched": false, "pos": 5, "at": 10}), 500);
        s.set("video", "2", json!({"watched": true}), 500);
        s.connect("http://x".into(), "k".into());
        assert!(s.request().changes.is_empty(), "erst holen, dann senden");
        let applied = s.finish(Answer { seq: 7, changes: vec![
            ch("sub", "B", 100, json!({"name": "pc"})),
            ch("video", "1", 100, json!({"watched": false, "pos": 9, "at": 20})),
            ch("video", "2", 100, json!({"watched": false, "pos": 9, "at": 20})),
        ], ..Default::default() }, 1000);
        assert_eq!(applied.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(), ["B", "1"]);
        let sent = s.request().changes;
        assert_eq!(sent.iter().map(|c| (c.key.as_str(), c.updated)).collect::<Vec<_>>(), [("A", 1), ("2", 1000)]);
        // bestaetigt: danach nichts mehr zu senden
        s.finish(Answer { seq: 9, sent, ..Default::default() }, 1001);
        assert!(!s.has_unsent());
    }

    #[test]
    fn newest_wins_and_no_echo() {
        let mut s = joined();
        assert!(s.set("later", "v", json!({"a": 1}), 100) && !s.set("later", "v", json!({"a": 1}), 200));
        let sent = s.request().changes;
        // waehrend der Anfrage geloescht, Uhr geht nach
        assert!(s.set("later", "v", Value::Null, 50));
        assert!(s.finish(Answer { seq: 2, sent, ..Default::default() }, 0).is_empty());
        let c = &s.request().changes[0];
        assert_eq!((c.updated, &c.data), (101, &Value::Null));
        // aelter als die ungesendete eigene Aenderung: verliert; neuer: gewinnt, ohne Echo
        assert!(s.finish(Answer { seq: 3, changes: vec![ch("later", "v", 90, json!(1))], ..Default::default() }, 0).is_empty());
        assert_eq!(s.finish(Answer { seq: 4, changes: vec![ch("later", "v", 300, json!(2))], ..Default::default() }, 0).len(), 1);
        assert!(!s.has_unsent() && s.get("later", "v") == Some(&json!(2)));
        s.finish(Answer { reset: true, ..Default::default() }, 0);
        assert!(!s.joined() && s.request().since == 0);
    }
}
