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

pub struct Aria2 {
    agent: ureq::Agent,
    url: String,
    token: String,
    child: Option<Child>,
    cfg: LaunchConfig,
}

impl Aria2 {
    /// Verbindet sich mit einer bereits laufenden Instanz (gleiches Secret) oder startet aria2c.
    pub fn start(cfg: LaunchConfig) -> Result<Self, String> {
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
            let owner = a
                .call("aria2.getGlobalOption", vec![])
                .ok()
                .and_then(|o| o["stop-with-process"].as_str().map(str::to_owned));
            if owner.as_deref() == Some(std::process::id().to_string().as_str()) {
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
            .arg(format!("--stop-with-process={}", std::process::id()))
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
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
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
                let mut err = String::new();
                if let Some(mut s) = child.stderr.take() {
                    use std::io::Read;
                    let _ = s.read_to_string(&mut err);
                }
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
        // stderr nicht mehr lesen; Pipe schliessen, damit aria2c nie blockiert
        drop(child.stderr.take());
        self.child = Some(child);
        Ok(())
    }

    /// Wenn unser Kindprozess abgestuerzt ist: neu starten.
    pub fn ensure_running(&mut self) -> Result<bool, String> {
        let died = match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(Some(_))),
            None => self.call("aria2.getVersion", vec![]).is_err(),
        };
        if died {
            self.child = None;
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
