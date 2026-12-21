//! Video-Teile, die der eigene Abschnitts-Downloader (`crate::chunked`) laedt (YouTube).
//! Fuer die Karten sehen sie aus wie aria2-Downloads (gleiche Statusfelder), Pause,
//! Nur-WLAN, Multilink, Linkerneuerung und automatische Wiederholung laufen hier.
use super::{Manager, Value};
use crate::chunked::{self, Download, State, Status};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Kennung eigener Teile: aria2-gids sind hexadezimal, beginnen also nie mit 'x'
pub(super) fn is_fast(gid: &str) -> bool {
    gid.starts_with('x')
}

/// Pause nach einem Fehler (kein abgelaufener Link), bevor es erneut versucht wird
const RETRY_AFTER: Duration = Duration::from_secs(30);

pub(super) struct FastPart {
    url: String,
    ua: String,
    path: PathBuf,
    conns: usize,
    wifi_only: bool,
    dl: Option<Download>,
    user_paused: bool,
    wifi_paused: bool,
    retry_at: Option<Instant>,
    /// Fehlertext; `handled` = Fehler wurde schon ausgewertet
    failed: Option<String>,
    handled: bool,
    last: Option<Status>,
}

impl Manager {
    /// Neuen Teil anlegen und (sofern erlaubt) starten
    pub(super) fn fast_start(&mut self, gid: &str, url: &str, ua: &str, path: &Path, conns: usize, wifi_only: bool) {
        self.fast.insert(
            gid.to_string(),
            FastPart {
                url: url.to_string(),
                ua: ua.to_string(),
                path: path.to_path_buf(),
                conns,
                wifi_only,
                dl: None,
                user_paused: false,
                wifi_paused: wifi_only && !self.net.wifi,
                retry_at: None,
                failed: None,
                handled: false,
                last: None,
            },
        );
        if !(wifi_only && !self.net.wifi) {
            self.fast_launch(gid);
        }
    }

    fn fast_launch(&mut self, gid: &str) {
        let multilink = self.ml.enabled();
        let proxy_base = self.ml.proxy_url();
        let Some(p) = self.fast.get_mut(gid) else { return };
        // Ueber den Multilink-Proxy: bei Multilink (WLAN + Mobil) oder Nur-WLAN (bleibt im WLAN).
        // Die gid als Proxy-Benutzer ordnet die Verbindungen dem Download zu.
        let proxy = proxy_base
            .filter(|_| multilink || p.wifi_only)
            .map(|b| b.replacen("http://", &format!("http://{gid}:ferrodl@"), 1));
        self.ml.set_wifi_only(gid, p.wifi_only);
        let required = p.wifi_only && proxy.is_some();
        if let Some(mut old) = p.dl.take() {
            old.stop(true);
        }
        p.dl = Some(Download::start(&p.url, &p.ua, &p.path, p.conns, proxy, required));
        p.user_paused = false;
        p.wifi_paused = false;
        p.retry_at = None;
        p.failed = None;
        p.handled = false;
    }

    pub(super) fn fast_pause(&mut self, gid: &str) {
        if let Some(p) = self.fast.get_mut(gid) {
            if let Some(dl) = p.dl.as_mut() {
                dl.stop(true);
            }
            p.user_paused = true;
            p.wifi_paused = false;
            p.retry_at = None;
        }
    }

    /// Fortsetzen; Err bei Nur-WLAN ohne WLAN (wartet dann automatisch)
    pub(super) fn fast_resume(&mut self, gid: &str) -> bool {
        let Some(p) = self.fast.get_mut(gid) else { return true };
        let running = p.dl.as_ref().is_some_and(|d| d.status().state == State::Running);
        if running {
            return true;
        }
        if p.wifi_only && !self.net.wifi {
            p.user_paused = false;
            p.wifi_paused = true;
            return false;
        }
        self.fast_launch(gid);
        true
    }

    pub(super) fn fast_pause_all(&mut self, pause: bool) {
        let gids: Vec<String> = self.fast.keys().cloned().collect();
        for g in gids {
            if pause {
                self.fast_pause(&g);
            } else if self.fast.get(&g).is_some_and(|p| p.user_paused) {
                self.fast_resume(&g);
            }
        }
    }

    /// Teil anhalten und vergessen (Dateien entfernt der Aufrufer)
    pub(super) fn fast_remove(&mut self, gid: &str) {
        if let Some(mut p) = self.fast.remove(gid) {
            if let Some(dl) = p.dl.as_mut() {
                dl.stop(false);
            }
        }
        self.ml.set_wifi_only(gid, false);
    }

    /// Fortschritt einsammeln, Nur-WLAN, Fehler und Wiederholungen behandeln
    pub(super) fn fast_tick(&mut self) {
        let gids: Vec<String> = self.fast.keys().cloned().collect();
        let mut refresh = Vec::new();
        let mut launch = Vec::new();
        let now = Instant::now();
        for g in &gids {
            let (wifi, available) = (self.net.wifi, self.net.available);
            let Some(p) = self.fast.get_mut(g) else { continue };
            let st = p.dl.as_ref().map(Download::status);
            if let Some(s) = &st {
                p.last = Some(s.clone());
            }
            let state = st.map(|s| s.state);
            // Nur WLAN: ohne WLAN anhalten, mit WLAN weiter
            if p.wifi_only && !wifi && state == Some(State::Running) {
                if let Some(dl) = p.dl.as_mut() {
                    dl.stop(true);
                }
                p.wifi_paused = true;
                continue;
            }
            if p.wifi_paused && wifi && !p.user_paused {
                launch.push(g.clone());
                continue;
            }
            match state {
                Some(State::Failed(msg, expired)) if !p.handled => {
                    p.handled = true;
                    p.failed = Some(msg);
                    if expired {
                        refresh.push(g.clone());
                    } else {
                        p.retry_at = Some(now + RETRY_AFTER);
                    }
                }
                _ => {}
            }
            if p.retry_at.is_some_and(|t| t <= now) && available && !(p.wifi_only && !wifi) {
                launch.push(g.clone());
            }
        }
        for g in launch {
            self.fast_launch(&g);
        }
        for g in refresh {
            // Link abgelaufen: Video neu aufloesen (ersetzt diesen Teil, Daten bleiben)
            if !self.video_part_failed(&g, "403") {
                if let Some(p) = self.fast.get_mut(&g) {
                    p.failed = Some(format!(
                        "{} – Link wurde schon mehrfach erneuert, bitte „Wiederholen“",
                        p.failed.clone().unwrap_or_default()
                    ));
                }
            }
        }
    }

    /// Status im Format von aria2 (tellStatus), damit die Karten gleich behandelt werden
    pub(super) fn fast_values(&self) -> Vec<(String, Value)> {
        let now = Instant::now();
        self.fast
            .iter()
            .map(|(g, p)| {
                let last = p.last.clone();
                let (total, done, speed) = last.as_ref().map_or_else(
                    || (0, 0, 0),
                    |s| (s.total, s.done, if s.state == State::Running { s.speed } else { 0 }),
                );
                let note = last.as_ref().and_then(|s| s.note.clone()).unwrap_or_default();
                let state = last.map(|s| s.state);
                let (status, msg) = if p.user_paused || p.wifi_paused {
                    ("paused", String::new())
                } else if let Some(f) = &p.failed {
                    let msg = match p.retry_at {
                        Some(_) if !self.net.available => format!("{f} – wartet auf Netz"),
                        Some(t) => format!("{f} – neuer Versuch in {} s", t.saturating_duration_since(now).as_secs()),
                        None => f.clone(),
                    };
                    ("error", msg)
                } else {
                    match state {
                        Some(State::Done) => ("complete", String::new()),
                        Some(State::Paused) => ("paused", String::new()),
                        _ => ("active", String::new()),
                    }
                };
                let v = json!({
                    "gid": g,
                    "status": status,
                    "totalLength": total.to_string(),
                    "completedLength": done.to_string(),
                    "downloadSpeed": speed.to_string(),
                    "errorCode": "",
                    "errorMessage": msg,
                    "note": note,
                });
                (g.clone(), v)
            })
            .collect()
    }

    /// Automatischer neuer Versuch geplant?
    pub(super) fn fast_retrying(&self, gid: &str) -> bool {
        self.fast.get(gid).is_some_and(|p| p.retry_at.is_some())
    }

    /// Laedt gerade oder versucht es gleich wieder (nicht: wartet auf Netz/WLAN)
    pub(super) fn fast_busy(&self) -> bool {
        self.fast.values().any(|p| {
            let running = p.dl.is_some() && p.last.as_ref().is_none_or(|s| s.state == State::Running);
            let retry = p.retry_at.is_some() && self.net.available && (self.net.wifi || !p.wifi_only);
            !p.wifi_paused && !p.user_paused && (running || retry)
        })
    }

    /// Laeuft oder wartet (Dienst am Leben halten), Summe der Geschwindigkeit
    pub(super) fn fast_activity(&self) -> (usize, u64) {
        let mut n = 0;
        let mut speed = 0;
        for p in self.fast.values() {
            let st = p.last.as_ref();
            let running = st.is_some_and(|s| s.state == State::Running);
            if running || p.wifi_paused || p.retry_at.is_some() || (p.dl.is_some() && st.is_none()) {
                n += 1;
            }
            if running {
                speed += st.map_or(0, |s| s.speed);
            }
        }
        (n, speed)
    }
}

/// Teil fertig auf der Platte? (keine Statusdatei mehr)
pub(super) fn done_on_disk(path: &Path) -> bool {
    path.exists() && !chunked::state_file(path).exists()
}
