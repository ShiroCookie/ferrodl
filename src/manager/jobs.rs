//! Video-Downloads im Manager: ein Video = eine Karte. Die Streams (Bild, Ton) laufen in einem
//! versteckten Arbeitsordner, YouTube ueber den eigenen Abschnitts-Downloader (siehe fast.rs),
//! alles andere als normale aria2-Downloads; sind alle fertig, schneidet und fuegt ffmpeg zusammen.
use super::fast::{self, is_fast};
use super::{fmt_eta, human, new_gid, num, url_name, AddOpts, Cmd, Manager, Meta, Row};
use crate::probe::free_name_except;
use crate::video::{self, PartFile, Quality, VideoInfo};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Unterordner des Zielordners fuer Teil-Streams und Hilfsdateien
const WORK_DIR: &str = ".ferrodl";
/// So oft werden abgelaufene Stream-Links automatisch neu geholt
const MAX_REFRESH: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(super) enum JobState {
    /// Link wird aufgeloest (NewPipeExtractor)
    Extracting,
    Downloading,
    /// SponsorBlock + ffmpeg; Text = aktueller Schritt
    Processing(String),
    Done,
    Failed(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct JobPart {
    gid: String,
    file: PartFile,
    /// eigener Abschnitts-Downloader: (Link, User-Agent), sonst aria2
    #[serde(default)]
    fast: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct VideoJob {
    key: String,
    url: String,
    quality: Quality,
    dir: Option<PathBuf>,
    wifi_only: bool,
    #[serde(default)]
    info: Option<VideoInfo>,
    #[serde(default)]
    parts: Vec<JobPart>,
    state: JobState,
    #[serde(default)]
    dest: Option<PathBuf>,
    /// Ergebnis der Nachbearbeitung (SponsorBlock)
    #[serde(default)]
    note: String,
    #[serde(default)]
    refreshes: u32,
    /// fertig seit (Unix-Sekunden), zum Sortieren mit dem Verlauf
    #[serde(default)]
    finished: u64,
    /// herausgeschnittene Bereiche (Zeit im Original)
    #[serde(default)]
    cuts: Vec<(f64, f64)>,
}

/// Ergebnis des Nachbearbeitungs-Threads
#[derive(Debug)]
pub struct Processed {
    path: PathBuf,
    note: String,
    removed: f64,
    cuts: Vec<(f64, f64)>,
    /// SponsorBlock-Segmente mit Aktion; None = nicht abgefragt oder nicht erreichbar
    segments: Option<Vec<(video::Segment, video::SbAction)>>,
}

impl VideoJob {
    /// YouTube-ID, sonst die Adresse (wie in subs.rs)
    pub(super) fn video_key(&self) -> String {
        self.info.as_ref().filter(|i| i.is_youtube()).map_or_else(|| crate::subs::key_of(&self.url), |i| i.id.clone())
    }

    pub(super) fn cuts(&self) -> &[(f64, f64)] {
        &self.cuts
    }

    pub(super) fn state(&self) -> &JobState {
        &self.state
    }

    pub(super) fn file(&self) -> Option<String> {
        self.dest.as_ref().map(|d| d.display().to_string())
    }

    pub(super) fn title(&self) -> String {
        self.info.as_ref().map(|i| i.title.clone()).unwrap_or_else(|| url_name(&self.url))
    }
}

impl Manager {
    fn jobs_path(&self) -> PathBuf {
        self.settings.data_dir.join("videos.json")
    }

    fn save_jobs(&self) {
        if let Ok(d) = serde_json::to_vec(&self.jobs) {
            let _ = std::fs::write(self.jobs_path(), d);
        }
    }

    pub(super) fn load_jobs(&mut self) {
        self.jobs = std::fs::read(self.jobs_path())
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default();
        for i in 0..self.jobs.len() {
            match self.jobs[i].state {
                // App war beim Aufloesen/Nachbearbeiten beendet: dort weitermachen
                JobState::Extracting => {
                    let (key, url, q) = (self.jobs[i].key.clone(), self.jobs[i].url.clone(), self.jobs[i].quality);
                    self.spawn_extract(key, url, q);
                }
                JobState::Processing(_) => self.jobs[i].state = JobState::Downloading,
                _ => {}
            }
            // Teile des eigenen Downloaders weiterladen (aria2 setzt seine selbst fort)
            if self.jobs[i].state == JobState::Downloading {
                let wifi_only = self.jobs[i].wifi_only;
                let conns = self.fast_conns();
                for p in self.jobs[i].parts.clone() {
                    if let Some((url, ua)) = &p.fast {
                        if !Self::part_done_on_disk(&p) {
                            self.fast_start(&p.gid, url, ua, &p.file.path, conns, wifi_only);
                        }
                    }
                }
            }
        }
    }

    /// Verbindungen fuer YouTube: wie eingestellt, hoechstens 8 (sonst antwortet YouTube mit 429)
    fn fast_conns(&self) -> usize {
        self.settings.max_connections.clamp(2, 8) as usize
    }

    /// Teil-Download anhalten und vergessen (aria2 oder eigener Downloader)
    fn stop_part(&mut self, gid: &str) {
        if is_fast(gid) {
            self.fast_remove(gid);
        } else if let Ok(st) = self.aria.call("aria2.tellStatus", vec![json!(gid), json!(["status"])]) {
            if matches!(st["status"].as_str(), Some("active" | "waiting" | "paused")) {
                let _ = self.aria.call("aria2.forceRemove", vec![json!(gid)]);
                for _ in 0..20 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    let s = self.aria.call("aria2.tellStatus", vec![json!(gid), json!(["status"])]);
                    if s.map(|s| s["status"] == "removed").unwrap_or(true) {
                        break;
                    }
                }
            }
            let _ = self.aria.call("aria2.removeDownloadResult", vec![json!(gid)]);
        }
        self.drop_gid(gid);
    }

    pub(super) fn job_index(&self, key: &str) -> Option<usize> {
        self.jobs.iter().position(|j| j.key == key)
    }

    pub(super) fn jobs_busy(&self) -> usize {
        self.jobs.iter().filter(|j| matches!(j.state, JobState::Extracting | JobState::Processing(_))).count()
    }

    pub(super) fn part_gids(&self) -> HashSet<String> {
        self.jobs.iter().flat_map(|j| j.parts.iter().map(|p| p.gid.clone())).collect()
    }

    /// Neustart eines Teil-Downloads (neue gid) im Job nachziehen
    pub(super) fn remap_part(&mut self, old: &str, new: &str) {
        let mut hit = false;
        for p in self.jobs.iter_mut().flat_map(|j| j.parts.iter_mut()).filter(|p| p.gid == old) {
            p.gid = new.to_string();
            hit = true;
        }
        if hit {
            self.save_jobs();
        }
    }

    pub(super) fn start_video(&mut self, url: String, opts: &AddOpts) {
        let key = format!("v{}", new_gid());
        let quality = opts.quality.unwrap_or(self.settings.video.quality);
        self.jobs.insert(
            0,
            VideoJob {
                key: key.clone(),
                url: url.clone(),
                quality,
                dir: opts.dir.clone(),
                wifi_only: opts.wifi_only,
                info: None,
                parts: Vec::new(),
                state: JobState::Extracting,
                dest: None,
                note: String::new(),
                refreshes: 0,
                finished: 0,
                cuts: Vec::new(),
            },
        );
        self.save_jobs();
        self.spawn_extract(key, url, quality);
    }

    fn spawn_extract(&self, key: String, url: String, quality: Quality) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = video::extract(&url, quality).map_err(|e| match e {
                video::ExtractError::Unsupported => (true, String::new()),
                video::ExtractError::Failed(m) => (false, m),
            });
            let _ = tx.send(Cmd::VideoExtracted { key, result });
        });
    }

    pub(super) fn video_extracted(&mut self, key: String, result: Result<VideoInfo, (bool, String)>) -> Result<(), String> {
        let Some(i) = self.job_index(&key) else { return Ok(()) };
        let info = match result {
            Ok(info) => info,
            Err((true, _)) if self.jobs[i].parts.is_empty() => {
                // doch kein Video: als normaler Download laden
                let job = self.jobs.remove(i);
                self.save_jobs();
                let opts = AddOpts { dir: job.dir, wifi_only: job.wifi_only, no_video: true, ..Default::default() };
                let _ = self.tx.send(Cmd::Add(job.url, opts));
                return Ok(());
            }
            Err((_, msg)) => {
                self.jobs[i].state = JobState::Failed(format!("Video konnte nicht aufgelöst werden: {msg}"));
                self.save_jobs();
                return Ok(());
            }
        };
        let job = self.jobs[i].clone();
        let dir = job.dir.clone().unwrap_or_else(|| self.settings.download_dir.clone());
        let work = dir.join(WORK_DIR);
        std::fs::create_dir_all(&work).map_err(|e| format!("Ordner {} nicht nutzbar: {e}", work.display()))?;
        // Galerie/Player sollen die Teil-Dateien nicht einsammeln
        let _ = std::fs::write(work.join(".nomedia"), b"");
        // YouTube drosselt lange Einzelanfragen: dort laedt der eigene Abschnitts-Downloader
        // (crate::chunked). Fallback aria2 mit mehreren Verbindungen auf einem Netz (die
        // Links sind an die IP des Abrufs gebunden).
        let conns = if info.is_youtube() {
            self.settings.max_connections.clamp(2, 8)
        } else {
            self.settings.max_connections.clamp(1, 16)
        };
        let one_net = info.is_youtube();
        let ua = (!info.user_agent.is_empty()).then(|| info.user_agent.clone());
        let id: String = info.id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(40).collect();

        // alte Teile (Erneuern abgelaufener Links): aus aria2 nehmen, Daten nur behalten,
        // wenn Format gleich bleibt (dann setzt aria2 fort)
        let mut keep_files = HashSet::new();
        for p in &job.parts {
            self.stop_part(&p.gid);
            if info.streams.iter().any(|s| s.kind == p.file.kind && s.ext == p.file.ext) {
                keep_files.insert(p.file.path.clone());
            } else {
                remove_part_files(&p.file.path);
            }
        }

        let mut parts = Vec::new();
        for s in &info.streams {
            let name = format!("{id}-{key}.{}.{}", s.kind, s.ext);
            let path = work.join(&name);
            if info.is_youtube() && crate::chunked::allowed(&s.url) {
                if !keep_files.contains(&path) {
                    remove_part_files(&path);
                }
                let gid = format!("x{}", new_gid());
                let ua = ua.clone().unwrap_or_default();
                self.fast_start(&gid, &s.url, &ua, &path, self.fast_conns(), job.wifi_only);
                parts.push(JobPart {
                    gid,
                    file: PartFile { kind: s.kind.clone(), path, ext: s.ext.clone() },
                    fast: Some((s.url.clone(), ua)),
                });
                continue;
            }
            let add = AddOpts {
                out: Some(name.clone()),
                dir: Some(work.clone()),
                wifi_only: job.wifi_only,
                overwrite: !keep_files.contains(&path),
                user_agent: ua.clone(),
                ..Default::default()
            };
            let meta = Meta { wifi_only: job.wifi_only, name: Some(name), user_agent: ua.clone(), one_net, ..Default::default() };
            match self.add_uri(&s.url, conns, &add, meta) {
                Ok(gid) => parts.push(JobPart { gid, file: PartFile { kind: s.kind.clone(), path, ext: s.ext.clone() }, fast: None }),
                Err(e) => {
                    self.jobs[i].state = JobState::Failed(format!("Download nicht startbar: {e}"));
                    self.jobs[i].parts = parts;
                    self.save_jobs();
                    return Ok(());
                }
            }
        }
        let j = &mut self.jobs[i];
        j.info = Some(info);
        j.parts = parts;
        j.state = JobState::Downloading;
        self.save_jobs();
        Ok(())
    }

    /// Teil-Download eines Videos ist fehlgeschlagen (kein Netzproblem): die Stream-Links
    /// laufen nach einigen Stunden ab -> Video neu aufloesen und dort weiterladen.
    pub(super) fn video_part_failed(&mut self, gid: &str, _code: &str) -> bool {
        let Some(i) = self.jobs.iter().position(|j| j.parts.iter().any(|p| p.gid == gid)) else { return false };
        if self.jobs[i].refreshes >= MAX_REFRESH {
            return false;
        }
        self.jobs[i].refreshes += 1;
        self.jobs[i].state = JobState::Extracting;
        self.save_jobs();
        let (key, url, q) = (self.jobs[i].key.clone(), self.jobs[i].url.clone(), self.jobs[i].quality);
        self.spawn_extract(key, url, q);
        true
    }

    pub(super) fn is_job_cmd(&self, cmd: &Cmd) -> bool {
        let key = match cmd {
            Cmd::Pause(k) | Cmd::Resume(k) | Cmd::Move(k, _) | Cmd::Retry(k) | Cmd::Remove(k, _) => k,
            _ => return false,
        };
        key.starts_with('v') && self.job_index(key).is_some()
    }

    pub(super) fn job_cmd(&mut self, cmd: Cmd) -> Result<(), String> {
        let key = match &cmd {
            Cmd::Pause(k) | Cmd::Resume(k) | Cmd::Move(k, _) | Cmd::Retry(k) | Cmd::Remove(k, _) => k.clone(),
            _ => return Ok(()),
        };
        let Some(i) = self.job_index(&key) else { return Ok(()) };
        let gids: Vec<String> = self.jobs[i].parts.iter().map(|p| p.gid.clone()).collect();
        match cmd {
            Cmd::Pause(_) => {
                for g in &gids {
                    if is_fast(g) {
                        self.fast_pause(g);
                        continue;
                    }
                    let _ = self.aria.call("aria2.pause", vec![json!(g)]);
                    if let Some(m) = self.meta.get_mut(g) {
                        m.wifi_paused = false;
                    }
                }
                self.save_meta();
            }
            Cmd::Resume(_) => {
                if self.jobs[i].wifi_only && !self.net.wifi {
                    for g in &gids {
                        if is_fast(g) {
                            self.fast_resume(g);
                        } else {
                            self.meta_mut(g).wifi_paused = true;
                        }
                    }
                    self.save_meta();
                    return Err("Kein WLAN – dieses Video lädt automatisch weiter, sobald WLAN da ist.".into());
                }
                for g in &gids {
                    if is_fast(g) {
                        self.fast_resume(g);
                    } else {
                        let _ = self.aria.call("aria2.unpause", vec![json!(g)]);
                    }
                }
            }
            Cmd::Move(_, how) => {
                let (pos, mode) = if how == 0 { (0, "POS_SET") } else { (how, "POS_CUR") };
                // bei "nach vorn" den letzten Teil zuerst verschieben, damit die Reihenfolge bleibt
                for g in gids.iter().rev().filter(|g| !is_fast(g)) {
                    let _ = self.aria.call("aria2.changePosition", vec![json!(g), json!(pos), json!(mode)]);
                }
            }
            Cmd::Retry(_) => {
                self.jobs[i].refreshes = 0;
                if self.parts_complete(i) {
                    self.start_processing(i);
                } else {
                    for g in &gids {
                        self.retry.remove(g);
                    }
                    self.jobs[i].state = JobState::Extracting;
                    let (url, q) = (self.jobs[i].url.clone(), self.jobs[i].quality);
                    self.spawn_extract(key, url, q);
                }
                self.save_jobs();
            }
            Cmd::Remove(_, delete) => {
                let job = self.jobs.remove(i);
                for p in &job.parts {
                    if is_fast(&p.gid) {
                        self.fast_remove(&p.gid);
                        self.drop_gid(&p.gid);
                        remove_part_files(&p.file.path);
                        continue;
                    }
                    match self.aria.call("aria2.tellStatus", vec![json!(p.gid), json!(super::KEYS)]) {
                        Ok(st) if matches!(st["status"].as_str(), Some("active" | "waiting" | "paused")) => {
                            let _ = self.aria.call("aria2.forceRemove", vec![json!(p.gid)]);
                            // Teil-Dateien werden geloescht, sobald aria2 gestoppt hat
                            self.purge.insert(p.gid.clone(), (true, st));
                        }
                        Ok(_) => {
                            let _ = self.aria.call("aria2.removeDownloadResult", vec![json!(p.gid)]);
                            self.drop_gid(&p.gid);
                        }
                        Err(_) => self.drop_gid(&p.gid),
                    }
                    remove_part_files(&p.file.path);
                }
                cleanup_work_dir(&job);
                if delete {
                    if let Some(d) = &job.dest {
                        let _ = std::fs::remove_file(d);
                    }
                }
                self.save_jobs();
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn clear_finished_jobs(&mut self) {
        let before = self.jobs.len();
        self.jobs.retain(|j| j.state != JobState::Done);
        if self.jobs.len() != before {
            self.save_jobs();
        }
    }

    /// Teil fertig? Auch wenn aria2 ihn nach einem Neustart nicht mehr kennt (fertige
    /// Downloads stehen nicht in der Session): Datei da und keine .aria2-Steuerdatei.
    fn part_done_on_disk(p: &JobPart) -> bool {
        fast::done_on_disk(&p.file.path) && !ctrl_file(&p.file.path).exists()
    }

    fn parts_complete(&self, i: usize) -> bool {
        !self.jobs[i].parts.is_empty() && self.jobs[i].parts.iter().all(Self::part_done_on_disk)
    }

    fn start_processing(&mut self, i: usize) {
        let job = self.jobs[i].clone();
        let Some(info) = job.info.clone() else { return };
        let dir = job.dir.clone().unwrap_or_else(|| self.settings.download_dir.clone());
        let parts: Vec<PartFile> = job.parts.iter().map(|p| p.file.clone()).collect();
        let ext = video::output_ext(job.quality, self.settings.video.container, &parts);
        let name = format!("{}.{ext}", video::file_title(&info.title));
        let busy = self.busy_paths();
        let target = dir.join(&name);
        let dest = if target.exists() || busy.contains(&target) {
            dir.join(free_name_except(&dir, &name, |p| busy.contains(p)))
        } else {
            target
        };
        let settings = self.settings.video.clone();
        let ffmpeg = self.settings.ffmpeg.clone();
        let work = dir.join(WORK_DIR).join(&job.key);
        let quality = job.quality;
        let key = job.key.clone();
        let tx = self.tx.clone();
        self.jobs[i].state = JobState::Processing(if info.is_youtube() && !settings.sb_wanted().is_empty() {
            "SponsorBlock & Zusammenfügen…".into()
        } else {
            "Zusammenfügen…".into()
        });
        self.save_jobs();
        std::thread::spawn(move || {
            let mut sb_err = None;
            let segments = if info.is_youtube() {
                video::sponsor_segments(&info.id, &settings.sb_wanted()).unwrap_or_else(|e| {
                    sb_err = Some(e);
                    Vec::new()
                })
            } else {
                Vec::new()
            };
            let result = video::postprocess(&ffmpeg, &parts, &info.title, info.duration, &segments, &settings, quality, &work, &dest)
                .map(|r| {
                    let mut note = r.sb_note;
                    let asked = info.is_youtube() && !settings.sb_wanted().is_empty() && sb_err.is_none();
                    if let Some(e) = sb_err {
                        note = format!("SponsorBlock nicht erreichbar, ungeschnitten gespeichert ({e})");
                    } else if note.is_empty() && info.is_youtube() && !settings.sb_wanted().is_empty() {
                        note = "Keine SponsorBlock-Segmente".into();
                    }
                    Processed {
                        path: r.path,
                        note,
                        removed: r.removed,
                        cuts: r.cuts,
                        segments: asked.then(|| segments.iter().map(|s| (s.clone(), settings.sb_action(&s.category))).collect()),
                    }
                });
            let _ = std::fs::remove_dir_all(&work);
            let _ = tx.send(Cmd::VideoProcessed { key, result });
        });
    }

    /// Statistik: ein fertiger Download und was SponsorBlock dabei gefunden hat
    fn record_download(&mut self, i: usize, p: &Processed) {
        let j = &self.jobs[i];
        let Some(info) = j.info.as_ref() else { return };
        let now = super::history::now_secs();
        let (id, title) = (info.id.clone(), info.title.clone());
        let key = format!("{now}/{id}");
        // so nennt yt-dlp (und damit Hyperbolic) die Seiten
        let site = match info.service.as_str() {
            "YouTube" => "Youtube",
            "SoundCloud" => "Soundcloud",
            s => s,
        };
        let size = std::fs::metadata(&p.path).map_or(0, |m| m.len());
        let download = json!({
            "timestamp": now, "id": id, "title": title, "site": site,
            "duration": (info.duration - p.removed).max(0.0), "bytes": size,
        });
        let sponsor = p.segments.as_ref().map(|list| {
            let list: Vec<Value> = list.iter()
                .map(|(s, a)| json!({ "category": s.category, "start": s.start, "end": s.end, "action": a }))
                .collect();
            json!({
                "timestamp": now, "id": id, "title": title, "url": crate::subs::url_of(&j.video_key()),
                "duration": info.duration, "segments": list,
            })
        });
        self.record("download", &key, download);
        if let Some(sponsor) = sponsor {
            // erneuter Download desselben Videos ersetzt die alte Auswertung
            let old: Vec<String> = self.sync.store.all("sponsor").filter(|(_, e)| e.own && e.data["id"] == id.as_str()).map(|(k, _)| k.clone()).collect();
            for k in old.iter().filter(|k| **k != key) {
                self.record("sponsor", k, Value::Null);
            }
            self.record("sponsor", &key, sponsor);
        }
    }

    pub(super) fn video_processed(&mut self, key: String, result: Result<Processed, String>) {
        let Some(i) = self.job_index(&key) else { return };
        match result {
            Ok(p) => {
                cleanup_work_dir(&self.jobs[i]);
                let parts = std::mem::take(&mut self.jobs[i].parts);
                for part in &parts {
                    if is_fast(&part.gid) {
                        self.fast_remove(&part.gid);
                    }
                    let _ = self.aria.call("aria2.removeDownloadResult", vec![json!(part.gid)]);
                    self.drop_gid(&part.gid);
                    remove_part_files(&part.file.path);
                }
                if let Some(work) = parts.first().and_then(|p| p.file.path.parent()) {
                    remove_work_if_empty(work);
                }
                self.record_download(i, &p);
                let j = &mut self.jobs[i];
                j.dest = Some(p.path);
                j.note = p.note;
                j.cuts = p.cuts;
                j.state = JobState::Done;
                j.finished = super::history::now_secs();
            }
            Err(e) => self.jobs[i].state = JobState::Failed(format!("Nachbearbeitung fehlgeschlagen: {e}")),
        }
        self.save_jobs();
    }

    /// Karten fuer die Videos; fertige Teile loesen die Nachbearbeitung aus.
    /// Rueckgabe: (laufende Videos oben, fertige unten)
    pub(super) fn update_jobs(&mut self, by_gid: &HashMap<String, Value>) -> (Vec<Row>, Vec<(u64, Row)>) {
        let ready: Vec<usize> = (0..self.jobs.len())
            .filter(|&i| {
                let j = &self.jobs[i];
                j.state == JobState::Downloading
                    && !j.parts.is_empty()
                    && j.parts.iter().all(|p| {
                        by_gid.get(&p.gid).map_or_else(|| Self::part_done_on_disk(p), |v| v["status"] == "complete")
                    })
            })
            .collect();
        for i in ready {
            self.start_processing(i);
        }
        let (mut top, mut done) = (Vec::new(), Vec::new());
        for j in &self.jobs {
            let row = self.job_row(j, by_gid);
            if matches!(j.state, JobState::Done) {
                done.push((j.finished, row));
            } else {
                top.push(row);
            }
        }
        (top, done)
    }

    fn job_row(&self, j: &VideoJob, by_gid: &HashMap<String, Value>) -> Row {
        let mut info = j.info.as_ref().map(|i| format!("{} · {}", i.service, i.summary())).unwrap_or_default();
        if j.wifi_only {
            info = if info.is_empty() { "Nur WLAN".into() } else { format!("Nur WLAN · {info}") };
        }
        let mut row = Row {
            id: j.key.clone(),
            name: j.title(),
            url: j.url.clone(),
            progress: -1.0,
            info,
            ..Default::default()
        };
        match &j.state {
            JobState::Extracting => {
                row.state = "probing".into();
                row.state_text = if j.parts.is_empty() { "Video wird aufgelöst…" } else { "Links werden erneuert…" }.into();
            }
            JobState::Processing(step) => {
                row.state = "processing".into();
                row.state_text = step.clone();
            }
            JobState::Done => {
                row.state = "complete".into();
                row.state_text = "Fertig".into();
                row.progress = 1.0;
                if let Some(d) = &j.dest {
                    row.path = d.display().to_string();
                    row.sizes = std::fs::metadata(d).map(|m| human(m.len())).unwrap_or_default();
                    row.info = d.display().to_string();
                }
                if !j.note.is_empty() {
                    row.info = format!("{} · {}", row.info, j.note);
                }
            }
            JobState::Failed(msg) => {
                row.state = "error".into();
                row.state_text = "Fehler".into();
                row.error = msg.clone();
                row.failed = true;
            }
            JobState::Downloading => {
                let (mut total, mut done, mut speed) = (0u64, 0u64, 0u64);
                let mut known = true;
                let mut states = Vec::new();
                let mut error = String::new();
                let mut retry_text = None;
                let mut wifi_wait = false;
                let mut notes: Vec<String> = Vec::new();
                for p in &j.parts {
                    match by_gid.get(&p.gid) {
                        Some(v) => {
                            if let Some(n) = v["note"].as_str().filter(|n| !n.is_empty()) {
                                if !notes.iter().any(|x| x == n) {
                                    notes.push(n.to_string());
                                }
                            }
                            let t = num(&v["totalLength"]);
                            known &= t > 0;
                            total += t;
                            done += num(&v["completedLength"]);
                            speed += num(&v["downloadSpeed"]);
                            let st = v["status"].as_str().unwrap_or("").to_string();
                            if st == "error" && error.is_empty() {
                                let msg = v["errorMessage"].as_str().unwrap_or("");
                                error = match v["errorCode"].as_str().filter(|c| !c.is_empty()) {
                                    Some(code) => format!("Fehler {code}: {msg}"),
                                    None => msg.to_string(),
                                };
                                if let Some(due) = self.retry.get(&p.gid) {
                                    retry_text = Some(if !self.net.available {
                                        "Wartet auf Netz".to_string()
                                    } else {
                                        format!("Neuer Versuch in {} s", due.saturating_duration_since(std::time::Instant::now()).as_secs())
                                    });
                                }
                            }
                            wifi_wait |= st == "paused" && self.meta.get(&p.gid).is_some_and(|m| m.wifi_paused);
                            states.push(st);
                        }
                        None if Self::part_done_on_disk(p) => {
                            let len = std::fs::metadata(&p.file.path).map(|m| m.len()).unwrap_or(0);
                            total += len;
                            done += len;
                            states.push("complete".into());
                        }
                        None => states.push("missing".into()),
                    }
                }
                let has = |s: &str| states.iter().any(|x| x == s);
                let (state, text) = if has("error") || has("missing") {
                    if error.is_empty() {
                        error = "Teil-Download fehlt – bitte „Wiederholen“".into();
                    }
                    ("error", retry_text.unwrap_or_else(|| "Fehler".into()))
                } else if has("active") {
                    ("active", "Lädt".into())
                } else if has("waiting") {
                    ("waiting", "Wartet".into())
                } else if has("paused") {
                    ("paused", if wifi_wait { "Wartet auf WLAN".into() } else { "Pausiert".into() })
                } else {
                    ("active", "Lädt".into())
                };
                row.failed = state == "error"
                    && !j.parts.iter().any(|p| self.retry.contains_key(&p.gid) || self.fast_retrying(&p.gid));
                row.state = state.into();
                row.state_text = text;
                row.error = error;
                for n in notes {
                    row.info = format!("{} · {n}", row.info);
                }
                if known && total > 0 {
                    row.progress = done as f32 / total as f32;
                    row.sizes = format!("{} / {}", human(done), human(total));
                } else {
                    row.sizes = human(done);
                }
                if state == "active" {
                    row.speed = format!("{}/s", human(speed));
                    if speed > 0 && known && total > done {
                        row.eta = fmt_eta((total - done) / speed);
                    }
                }
            }
        }
        row
    }
}

fn ctrl_file(p: &Path) -> PathBuf {
    PathBuf::from(format!("{}.aria2", p.display()))
}

fn remove_part_files(p: &Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(ctrl_file(p));
    let chunks = crate::chunked::state_file(p);
    let _ = std::fs::remove_file(format!("{}.tmp", chunks.display()));
    let _ = std::fs::remove_file(chunks);
}

/// Arbeitsordner des Jobs entfernen; den gemeinsamen .ferrodl-Ordner nur, wenn er leer ist
fn cleanup_work_dir(job: &VideoJob) {
    if let Some(work) = job.parts.first().and_then(|p| p.file.path.parent()) {
        let _ = std::fs::remove_dir_all(work.join(&job.key));
        remove_work_if_empty(work);
    }
}

fn remove_work_if_empty(work: &Path) {
    let only_nomedia =
        std::fs::read_dir(work).map(|d| d.flatten().all(|e| e.file_name() == ".nomedia")).unwrap_or(false);
    if only_nomedia {
        let _ = std::fs::remove_dir_all(work);
    }
}
