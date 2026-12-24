//! Startet aria2c als Kindprozess und spricht es ueber JSON-RPC (HTTP, nur localhost) an.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub const RPC_PORT: u16 = 6801;
pub const USER_AGENT: &str = "Mozilla/5.0 (Linux; Android 14) FerroDL/0.1 aria2/1.37";

pub struct LaunchConfig {
    pub binary: PathBuf,
    pub data_dir: PathBuf,
    pub download_dir: PathBuf,
    pub ca_bundle: Option<PathBuf>,
    pub secret: String,
    pub max_concurrent: u32,
}

/// Android kann mehrere Activities (und damit mehrere android_main) im selben Prozess
/// gleichzeitig laufen lassen, z.B. nach einem App-Update. Nur einer darf aria2c starten.
static START_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub struct Aria2 {
    agent: ureq::Agent,
    url: String,
    token: String,
    child: Option<Child>,
    cfg: LaunchConfig,
}

impl Aria2 {
    /// Fuer Tests der Verwaltung: startet nichts, jeder Aufruf schlaegt fehl
    #[cfg(test)]
    pub fn offline() -> Self {
        let cfg = LaunchConfig { binary: PathBuf::new(), data_dir: PathBuf::new(), download_dir: PathBuf::new(), ca_bundle: None, secret: String::new(), max_concurrent: 1 };
        Aria2 { agent: ureq::agent(), url: "http://127.0.0.1:1/".into(), token: String::new(), child: None, cfg }
    }

    /// Verbindet sich mit einer bereits laufenden Instanz (gleiches Secret) oder startet aria2c.
    pub fn start(cfg: LaunchConfig) -> Result<Self, String> {
        let _guard = START_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(5)))
            .http_status_as_error(false)
            .proxy(None)
            .build()
            .into();
        let mut a = Aria2 {
            agent,
            url: format!("http://127.0.0.1:{RPC_PORT}/jsonrpc"),
            token: format!("token:{}", cfg.secret),
            child: None,
            cfg,
        };
        if a.call("aria2.getVersion", vec![]).is_ok() {
            // Gehoert die laufende Instanz zu diesem Prozess (Android: Activity neu erzeugt)?
            if a.owned_by_this_process() {
                return Ok(a);
            }
            // Rest einer frueheren App-Instanz: sauber beenden (speichert die Session), dann neu starten
            let _ = a.call("aria2.shutdown", vec![]);
            let deadline = Instant::now() + Duration::from_secs(6);
            while a.call("aria2.getVersion", vec![]).is_ok() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(150));
            }
        }
        a.spawn()?;
        Ok(a)
    }

    /// Laeuft die erreichbare aria2c-Instanz als Kind dieses Prozesses?
    fn owned_by_this_process(&self) -> bool {
        let me = std::process::id();
        if cfg!(target_os = "android") {
            // Kindprozesse mit dem Namen der aria2c-Binary suchen
            let name = self.cfg.binary.file_name().map(|n| n.to_string_lossy().into_owned());
            let Some(name) = name else { return false };
            let comm: String = name.chars().take(15).collect();
            let Ok(dir) = std::fs::read_dir("/proc") else { return false };
            dir.flatten().any(|e| {
                let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else { return false };
                // Format: pid (comm) state ppid ...
                let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else { return false };
                let ppid = stat[close + 1..].split_whitespace().nth(1).and_then(|p| p.parse::<u32>().ok());
                stat[open + 1..close] == comm && ppid == Some(me)
            })
        } else {
            self.call("aria2.getGlobalOption", vec![])
                .ok()
                .and_then(|o| o["stop-with-process"].as_str().map(str::to_owned))
                .is_some_and(|p| p == me.to_string())
        }
    }

    fn spawn(&mut self) -> Result<(), String> {
        let c = &self.cfg;
        std::fs::create_dir_all(&c.data_dir).map_err(|e| format!("Datenordner: {e}"))?;
        let session = c.data_dir.join("aria2.session");
        if !session.exists() {
            std::fs::write(&session, b"").map_err(|e| format!("Session-Datei: {e}"))?;
        }
        let mut cmd = Command::new(&c.binary);
        cmd.arg("--enable-rpc=true")
            .arg(format!("--rpc-listen-port={RPC_PORT}"))
            .arg("--rpc-listen-all=false")
            .arg(format!("--rpc-secret={}", c.secret))
            .arg(format!("--dir={}", c.download_dir.display()))
            .arg(format!("--input-file={}", session.display()))
            .arg(format!("--save-session={}", session.display()))
            .arg("--save-session-interval=10")
            .arg(format!("--max-concurrent-downloads={}", c.max_concurrent))
            // Standard: 1 Verbindung; pro Download wird das nach der Range-Pruefung ueberschrieben
            .arg("--split=1")
            .arg("--max-connection-per-server=1")
            .arg("--min-split-size=1M")
            .arg("--continue=true")
            .arg("--auto-file-renaming=true")
            .arg("--file-allocation=none")
            .arg("--max-tries=5")
            .arg("--retry-wait=3")
            .arg("--connect-timeout=30")
            .arg("--timeout=60")
            .arg("--disk-cache=16M")
            .arg("--content-disposition-default-utf8=true")
            .arg("--max-download-result=200")
            // getaddrinfo statt c-ares: auf Android gibt es keine /etc/resolv.conf
            .arg("--async-dns=false")
            .arg(format!("--user-agent={USER_AGENT}"))
            .arg("--summary-interval=0")
            .arg("--console-log-level=error")
            .arg(format!("--log={}", c.data_dir.join("aria2.log").display()))
            .arg("--log-level=warn")
            // no_proxy darf den lokalen Multilink-Proxy nicht aushebeln
            .env_remove("no_proxy")
            .env_remove("NO_PROXY")
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        // stderr in eine Datei, nicht in eine Pipe: eine Pipe, die niemand mehr liest,
        // beendet aria2c bei der naechsten Fehlermeldung per SIGPIPE.
        let stderr_path = c.data_dir.join("aria2-stderr.log");
        match std::fs::File::create(&stderr_path) {
            Ok(f) => cmd.stderr(Stdio::from(f)),
            Err(_) => cmd.stderr(Stdio::null()),
        };
        // Auf Android haelt aria2c den Elternprozess faelschlich fuer beendet (die Pruefung
        // scheitert in der App-Sandbox) und faehrt nach ~1 s herunter. Dort beendet Android
        // ohnehin alle Prozesse der App gemeinsam.
        if !cfg!(target_os = "android") {
            cmd.arg(format!("--stop-with-process={}", std::process::id()));
        }
        if let Some(ca) = &c.ca_bundle {
            cmd.arg(format!("--ca-certificate={}", ca.display()));
        }
        // Alte Logdatei klein halten
        let _ = std::fs::remove_file(c.data_dir.join("aria2.log"));

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("aria2c ({}) konnte nicht gestartet werden: {e}", c.binary.display()))?;

        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                let err = std::fs::read_to_string(&stderr_path).unwrap_or_default();
                return Err(format!("aria2c beendet ({status}): {}", err.trim()));
            }
            if self.call("aria2.getVersion", vec![]).is_ok() {
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                return Err("aria2c antwortet nicht auf RPC".into());
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        self.child = Some(child);
        Ok(())
    }

    /// Wenn unser Kindprozess abgestuerzt ist: neu starten.
    pub fn ensure_running(&mut self) -> Result<bool, String> {
        let died = match self.child.as_mut() {
            Some(c) => match c.try_wait() {
                Ok(Some(status)) => {
                    let err = std::fs::read_to_string(self.cfg.data_dir.join("aria2-stderr.log"))
                        .unwrap_or_default();
                    crate::log_msg(&format!("aria2c beendet ({status}): {}", err.trim()));
                    self.child = None;
                    // Laeuft trotzdem eine aria2c-Instanz dieses Prozesses (von einer parallelen
                    // Activity gestartet)? Dann uebernehmen statt neu starten.
                    self.call("aria2.getVersion", vec![]).is_err()
                }
                _ => false,
            },
            None => self.call("aria2.getVersion", vec![]).is_err(),
        };
        if died {
            let _guard = START_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            self.child = None;
            // Inzwischen von einer parallelen Instanz neu gestartet?
            if self.call("aria2.getVersion", vec![]).is_ok() {
                return Ok(false);
            }
            self.spawn()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn call(&self, method: &str, params: Vec<Value>) -> Result<Value, String> {
        let mut p = vec![Value::String(self.token.clone())];
        p.extend(params);
        let body = json!({"jsonrpc": "2.0", "id": "f", "method": method, "params": p});
        let resp = self
            .agent
            .post(&self.url)
            .send_json(&body)
            .map_err(|e| format!("RPC {method}: {e}"))?;
        let v: Value = resp
            .into_body()
            .read_json()
            .map_err(|e| format!("RPC {method}: {e}"))?;
        if let Some(err) = v.get("error") {
            return Err(err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unbekannter Fehler")
                .to_string());
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }

    pub fn shutdown(&mut self) {
        let _ = self.call("aria2.saveSession", vec![]);
        if let Some(mut c) = self.child.take() {
            let _ = self.call("aria2.shutdown", vec![]);
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = c.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Baut auf Android aus den System-Zertifikaten eine PEM-Datei fuer aria2 (OpenSSL).
pub fn build_ca_bundle(out: &Path) -> Option<PathBuf> {
    use std::collections::BTreeMap;
    let mut certs = BTreeMap::new();
    // Android 14+: Zertifikate kommen aus dem Conscrypt-APEX; aeltere: /system
    for dir in ["/apex/com.android.conscrypt/cacerts", "/system/etc/security/cacerts"] {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if certs.contains_key(&name) {
                    continue;
                }
                if let Ok(data) = std::fs::read_to_string(e.path()) {
                    // Nur den PEM-Block uebernehmen (die Dateien enthalten zusaetzlich Text)
                    if let (Some(s), Some(end)) = (
                        data.find("-----BEGIN CERTIFICATE-----"),
                        data.find("-----END CERTIFICATE-----"),
                    ) {
                        let end = end + "-----END CERTIFICATE-----".len();
                        certs.insert(name, data[s..end].to_string());
                    }
                }
            }
        }
    }
    if certs.is_empty() {
        return None;
    }
    let mut pem = String::new();
    for c in certs.values() {
        pem.push_str(c);
        pem.push('\n');
    }
    std::fs::write(out, pem).ok()?;
    Some(out.to_path_buf())
}
