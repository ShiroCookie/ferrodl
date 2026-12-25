//! Video-Downloads (YouTube & Co.): Link aufloesen (NewPipeExtractor, Java), SponsorBlock
//! abfragen und mit ffmpeg zusammenfuegen bzw. Segmente herausschneiden (nur Stream-Copy).
//! Einstellungen und Kategorien wie in Hyperbolic (src/config.rs).
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Quality {
    #[default]
    Best,
    P2160,
    P1440,
    P1080,
    P720,
    P480,
    /// Bestes Audio, Originalformat (kein Neukodieren)
    AudioBest,
    /// Audio als MP3 (wird kodiert)
    AudioMp3,
}

impl Quality {
    pub const ALL: [Quality; 8] = [
        Quality::Best,
        Quality::P2160,
        Quality::P1440,
        Quality::P1080,
        Quality::P720,
        Quality::P480,
        Quality::AudioBest,
        Quality::AudioMp3,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Quality::Best => "Beste Qualität",
            Quality::P2160 => "Max. 2160p (4K)",
            Quality::P1440 => "Max. 1440p",
            Quality::P1080 => "Max. 1080p",
            Quality::P720 => "Max. 720p",
            Quality::P480 => "Max. 480p",
            Quality::AudioBest => "Nur Audio (Original)",
            Quality::AudioMp3 => "Nur Audio (MP3)",
        }
    }

    /// Parameter fuer den Java-Extraktor
    pub fn arg(self) -> &'static str {
        match self {
            Quality::Best => "best",
            Quality::P2160 => "2160",
            Quality::P1440 => "1440",
            Quality::P1080 => "1080",
            Quality::P720 => "720",
            Quality::P480 => "480",
            Quality::AudioBest => "audio",
            Quality::AudioMp3 => "mp3",
        }
    }

    pub fn is_audio(self) -> bool {
        matches!(self, Quality::AudioBest | Quality::AudioMp3)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Container {
    /// MKV nimmt jeden Codec auf, daher nie Neukodierung noetig.
    #[default]
    Mkv,
    Mp4,
}

impl Container {
    pub const ALL: [Container; 2] = [Container::Mkv, Container::Mp4];
    pub fn label(self) -> &'static str {
        match self {
            Container::Mkv => "MKV (empfohlen)",
            Container::Mp4 => "MP4",
        }
    }
}

/// Was mit einer SponsorBlock-Kategorie passieren soll.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SbAction {
    #[default]
    Ignore,
    /// Als Kapitel markieren (nichts wird geschnitten)
    Mark,
    /// Herausschneiden (ffmpeg Stream-Copy, kein Neu-Kodieren)
    Remove,
}

impl SbAction {
    pub const ALL: [SbAction; 3] = [SbAction::Ignore, SbAction::Mark, SbAction::Remove];
    pub fn label(self) -> &'static str {
        match self {
            SbAction::Ignore => "Ignorieren",
            SbAction::Mark => "Markieren",
            SbAction::Remove => "Schneiden",
        }
    }
}

/// SponsorBlock-Kategorien: (API-Name, Anzeige)
pub const SB_CATEGORIES: [(&str, &str); 9] = [
    ("sponsor", "Sponsor"),
    ("selfpromo", "Eigenwerbung"),
    ("interaction", "Abo-/Like-Aufrufe"),
    ("intro", "Intro"),
    ("outro", "Outro / Abspann"),
    ("preview", "Vorschau / Rückblick"),
    ("hook", "Hook / Teaser"),
    ("filler", "Füller / Abschweifung"),
    ("music_offtopic", "Musik: Nicht-Musik-Teil"),
];

pub fn category_label(cat: &str) -> &str {
    SB_CATEGORIES.iter().find(|(k, _)| *k == cat).map_or(cat, |(_, l)| *l)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoSettings {
    pub quality: Quality,
    pub container: Container,
    /// Kategorie -> Aktion; fehlende Kategorien = ignorieren
    pub sponsor_actions: BTreeMap<String, SbAction>,
}

impl Default for VideoSettings {
    fn default() -> Self {
        VideoSettings {
            quality: Quality::Best,
            container: Container::Mkv,
            sponsor_actions: [
                ("sponsor", SbAction::Remove),
                ("selfpromo", SbAction::Remove),
                ("interaction", SbAction::Remove),
                ("intro", SbAction::Mark),
                ("outro", SbAction::Mark),
                ("preview", SbAction::Mark),
            ]
            .into_iter()
            .map(|(k, a)| (k.to_string(), a))
            .collect(),
        }
    }
}

impl VideoSettings {
    pub fn sb_action(&self, category: &str) -> SbAction {
        self.sponsor_actions.get(category).copied().unwrap_or_default()
    }

    /// Kategorien, die abgefragt werden muessen (nicht ignoriert)
    pub fn sb_wanted(&self) -> Vec<&'static str> {
        SB_CATEGORIES.iter().map(|(k, _)| *k).filter(|k| self.sb_action(k) != SbAction::Ignore).collect()
    }
}

// ---------------------------------------------------------------- Extraktion

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StreamRef {
    /// "video" (ohne Ton), "audio" oder "muxed" (Bild + Ton)
    pub kind: String,
    pub url: String,
    pub ext: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct VideoInfo {
    pub service: String,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub uploader: String,
    /// Sekunden (0 = unbekannt)
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub user_agent: String,
    pub streams: Vec<StreamRef>,
}

impl VideoInfo {
    pub fn is_youtube(&self) -> bool {
        self.service.eq_ignore_ascii_case("youtube")
    }

    pub fn summary(&self) -> String {
        self.streams.iter().map(|s| s.label.as_str()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" + ")
    }
}

#[derive(Debug)]
pub enum ExtractError {
    /// kein Video-Link (wie ein normaler Download behandeln)
    Unsupported,
    Failed(String),
}

/// Schnelle Vorpruefung: Links, die NewPipeExtractor kennt. Alles andere bleibt ein
/// normaler Download (der Extraktor bestaetigt bzw. lehnt anschliessend selbst ab).
pub fn is_video_url(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://").filter(|_| crate::probe::is_web(url)) else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("").to_ascii_lowercase();
    let host = host.rsplit('@').next().unwrap_or(&host).split(':').next().unwrap_or("");
    let is = |d: &str| host == d || host.ends_with(&format!(".{d}"));
    if std::env::var_os("FERRODL_FAKE_VIDEO").is_some() && rest.contains("fakevideo") {
        return true;
    }
    is("youtube.com") || is("youtu.be") || is("youtube-nocookie.com")
        || is("soundcloud.com") || is("bandcamp.com") || is("media.ccc.de") || is("framatube.org")
}

pub fn extract(url: &str, quality: Quality) -> Result<VideoInfo, ExtractError> {
    let json = extract_json(url, quality)?;
    parse_extract(&json)
}

fn parse_extract(json: &str) -> Result<VideoInfo, ExtractError> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| ExtractError::Failed(format!("Antwort unlesbar: {e}")))?;
    if v["ok"] != true {
        let msg = v["error"].as_str().unwrap_or("unbekannter Fehler").to_string();
        return Err(if v["unsupported"] == true { ExtractError::Unsupported } else { ExtractError::Failed(msg) });
    }
    let info: VideoInfo =
        serde_json::from_value(v).map_err(|e| ExtractError::Failed(format!("Antwort unvollständig: {e}")))?;
    if info.streams.is_empty() {
        return Err(ExtractError::Failed("Keine Streams gefunden".into()));
    }
    Ok(info)
}

#[cfg(target_os = "android")]
fn extract_json(url: &str, quality: Quality) -> Result<String, ExtractError> {
    crate::android_share::video_info(url, quality.arg())
        .ok_or_else(|| ExtractError::Failed("Java-Extraktor nicht erreichbar".into()))
}

/// Desktop: Java-Extraktor als Programm (FERRODL_JAVA_CP = Klassenpfad mit NewPipeExtractor),
/// fuer Tests FERRODL_FAKE_VIDEO = JSON-Datei mit fertiger Antwort.
#[cfg(not(target_os = "android"))]
fn extract_json(url: &str, quality: Quality) -> Result<String, ExtractError> {
    if let Some(f) = std::env::var_os("FERRODL_FAKE_VIDEO") {
        return std::fs::read_to_string(f).map_err(|e| ExtractError::Failed(e.to_string()));
    }
    let Some(cp) = std::env::var_os("FERRODL_JAVA_CP") else { return Err(ExtractError::Unsupported) };
    let out = Command::new("java")
        .arg("-cp")
        .arg(cp)
        .args(["dev.ferrodl.app.VideoExtractor", url, quality.arg()])
        .output()
        .map_err(|e| ExtractError::Failed(format!("java: {e}")))?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().rev().find(|l| l.starts_with('{')).map(str::to_owned)
        .ok_or_else(|| ExtractError::Failed(String::from_utf8_lossy(&out.stderr).trim().to_string()))
}

/// Java-Extraktor nach Kanaelen fragen; `cli` = Name der Abfrage im Desktop-Programm
pub(crate) fn channel_json(_method: &str, _cli: &str, text: &str) -> Result<serde_json::Value, String> {
    #[cfg(target_os = "android")]
    let json = crate::android_share::channel_query(_method, text).ok_or("Java-Extraktor nicht erreichbar")?;
    #[cfg(not(target_os = "android"))]
    let json = {
        let cp = std::env::var_os("FERRODL_JAVA_CP").ok_or("FERRODL_JAVA_CP fehlt")?;
        let out = Command::new("java").arg("-cp").arg(cp).args(["dev.ferrodl.app.VideoExtractor", text, _cli]).output();
        String::from_utf8_lossy(&out.map_err(|e| e.to_string())?.stdout).into_owned()
    };
    serde_json::from_str(json.trim()).map_err(|e| format!("Antwort unlesbar: {e}"))
}

/// Kanal-ID ("UC…") zu einem Kanal-Link wie youtube.com/@name (blockiert: Netzwerk)
pub fn channel_id(url: &str) -> Result<String, String> {
    let v = channel_json("channelId", "channel", url)?;
    match v["id"].as_str() {
        Some(id) => Ok(id.to_string()),
        None => Err(v["error"].as_str().unwrap_or("Kanal nicht gefunden").to_string()),
    }
}

/// Treffer der Kanalsuche
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub id: String,
    pub name: String,
    /// "Bestätigt · 21,5 Mio. Abonnenten", soweit bekannt
    pub about: String,
}

/// YouTube-Kanaele nach Namen suchen (blockiert: Netzwerk)
pub fn search_channels(query: &str) -> Result<Vec<Channel>, String> {
    parse_channels(&channel_json("searchChannels", "search", query)?)
}

fn parse_channels(v: &serde_json::Value) -> Result<Vec<Channel>, String> {
    let list = v["channels"].as_array().ok_or_else(|| v["error"].as_str().unwrap_or("unbekannter Fehler").to_string())?;
    let hits = list.iter().filter_map(|c| {
        let id = crate::subs::channel_id_in(c["url"].as_str()?)?;
        let name = c["name"].as_str().filter(|n| !n.is_empty())?;
        let mut about = Vec::new();
        if c["verified"] == true {
            about.push("Bestätigt".to_string());
        }
        // -1 = unbekannt
        if let Some(n) = c["subscribers"].as_u64() {
            about.push(format!("{} Abonnenten", short_count(n)));
        }
        Some(Channel { id, name: name.into(), about: about.join(" · ") })
    });
    Ok(hits.take(8).collect())
}

/// 950, 12.300, 21,4 Mio.
fn short_count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}.{:03}", n / 1_000, n % 1_000),
        _ => format!("{} Mio.", format!("{:.1}", n as f64 / 1e6).replace('.', ",").trim_end_matches(",0")),
    }
}

// ---------------------------------------------------------------- SponsorBlock

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub category: String,
    pub start: f64,
    pub end: f64,
}

/// SponsorBlock-Segmente (nur "skip"). Datenschutz: es wird nur ein 4-stelliges Praefix des
/// SHA-256 der Video-ID gesendet, die passenden Eintraege werden lokal herausgesucht.
pub fn sponsor_segments(video_id: &str, categories: &[&str]) -> Result<Vec<Segment>, String> {
    if categories.is_empty() {
        return Ok(Vec::new());
    }
    let hash = ring::digest::digest(&ring::digest::SHA256, video_id.as_bytes());
    let prefix: String = hash.as_ref()[..2].iter().map(|b| format!("{b:02x}")).collect();
    let base = std::env::var("FERRODL_SB_URL").unwrap_or_else(|_| "https://sponsor.ajay.app".into());
    let cats = serde_json::to_string(categories).unwrap_or_default();
    let url = format!("{base}/api/skipSegments/{prefix}");
    let resp = ureq::get(&url)
        .query("categories", &cats)
        .query("actionTypes", "[\"skip\"]")
        .config()
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .call()
        .map_err(|e| format!("SponsorBlock nicht erreichbar: {e}"))?;
    if resp.status() == 404 {
        return Ok(Vec::new()); // keine Segmente
    }
    if !resp.status().is_success() {
        return Err(format!("SponsorBlock: HTTP {}", resp.status()));
    }
    let body: serde_json::Value = resp
        .into_body()
        .read_json()
        .map_err(|e| format!("SponsorBlock: Antwort unlesbar: {e}"))?;
    Ok(parse_segments(&body, video_id))
}

fn parse_segments(body: &serde_json::Value, video_id: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    for v in body.as_array().into_iter().flatten().filter(|v| v["videoID"] == video_id) {
        for s in v["segments"].as_array().into_iter().flatten() {
            if s["actionType"] != "skip" {
                continue;
            }
            let (Some(a), Some(b)) = (s["segment"][0].as_f64(), s["segment"][1].as_f64()) else { continue };
            if b > a {
                out.push(Segment { category: s["category"].as_str().unwrap_or("").to_string(), start: a, end: b });
            }
        }
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// Ueberlappende/angrenzende Bereiche zusammenfassen, auf [0, duration] begrenzen
pub fn merge_ranges(mut r: Vec<(f64, f64)>, duration: f64) -> Vec<(f64, f64)> {
    let limit = if duration > 0.0 { duration } else { f64::MAX };
    r.retain(|(a, b)| b > a);
    r.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (a, b) in r {
        let (a, b) = (a.max(0.0), b.min(limit));
        if b <= a {
            continue;
        }
        match out.last_mut() {
            Some(last) if a <= last.1 + 0.05 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// Behaltene Abschnitte = alles ausser den geschnittenen Bereichen.
/// `None` fuer das Ende bedeutet "bis Dateiende" (Dauer evtl. ungenau).
pub fn keep_ranges(remove: &[(f64, f64)], duration: f64) -> Vec<(f64, Option<f64>)> {
    let mut out = Vec::new();
    let mut pos = 0.0;
    for &(a, b) in remove {
        if a - pos > 0.3 {
            out.push((pos, Some(a)));
        }
        pos = b;
    }
    if duration <= 0.0 || duration - pos > 0.3 {
        out.push((pos, None));
    }
    out
}

/// Zeit in der geschnittenen Fassung -> Zeit im Original
fn to_original(t: f64, remove: &[(f64, f64)]) -> f64 {
    remove.iter().fold(t, |t, (a, b)| if t >= *a { t + b - a } else { t })
}

/// Zeit im Original -> Zeit in der geschnittenen Datei
fn map_time(t: f64, remove: &[(f64, f64)]) -> f64 {
    let mut cut = 0.0;
    for &(a, b) in remove {
        if t >= b {
            cut += b - a;
        } else if t > a {
            cut += t - a;
        }
    }
    t - cut
}

/// Position (ms) in der geschnittenen Fassung -> im Original
pub fn ms_to_original(ms: u64, cuts: &[(f64, f64)]) -> u64 {
    (to_original(ms as f64 / 1000.0, cuts) * 1000.0).round() as u64
}

/// Position (ms) im Original -> in der geschnittenen Fassung
pub fn ms_to_played(ms: u64, cuts: &[(f64, f64)]) -> u64 {
    (map_time(ms as f64 / 1000.0, cuts) * 1000.0).round() as u64
}

// ---------------------------------------------------------------- ffmpeg

/// Ein heruntergeladener Teil-Stream
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PartFile {
    pub kind: String,
    pub path: PathBuf,
    pub ext: String,
}

pub struct PostResult {
    pub path: PathBuf,
    /// geschnittene Sekunden
    pub removed: f64,
    pub sb_note: String,
    /// geschnittene Bereiche (Zeit im Original)
    pub cuts: Vec<(f64, f64)>,
}

/// Dateiendung des Ergebnisses
pub fn output_ext(quality: Quality, container: Container, parts: &[PartFile]) -> &'static str {
    match quality {
        Quality::AudioMp3 => "mp3",
        Quality::AudioBest => match parts.first().map(|p| p.ext.as_str()) {
            Some("m4a") | Some("mp4") => "m4a",
            Some("mp3") => "mp3",
            Some("flac") => "flac",
            _ => "opus", // webm/ogg mit Opus -> Ogg-Container
        },
        _ => match container {
            Container::Mkv => "mkv",
            Container::Mp4 => "mp4",
        },
    }
}

fn muxer(ext: &str) -> &'static str {
    match ext {
        "mkv" => "matroska",
        "mp4" => "mp4",
        "m4a" => "ipod",
        "mp3" => "mp3",
        "flac" => "flac",
        _ => "ogg",
    }
}

fn concat_quote(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "'\\''"))
}

fn ffmeta_escape(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        if matches!(c, '=' | ';' | '#' | '\\' | '\n') {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

/// SponsorBlock anwenden und alles zu einer Datei zusammenfuehren (Stream-Copy).
/// `segments` sind die bereits abgefragten Segmente, `work` ein Ordner fuer Hilfsdateien.
#[allow(clippy::too_many_arguments)]
pub fn postprocess(
    ffmpeg: &Path,
    parts: &[PartFile],
    info_title: &str,
    duration: f64,
    segments: &[Segment],
    settings: &VideoSettings,
    quality: Quality,
    work: &Path,
    dest: &Path,
) -> Result<PostResult, String> {
    let remove = merge_ranges(
        segments.iter().filter(|s| settings.sb_action(&s.category) == SbAction::Remove).map(|s| (s.start, s.end)).collect(),
        duration,
    );
    let marked: Vec<&Segment> =
        segments.iter().filter(|s| settings.sb_action(&s.category) == SbAction::Mark).collect();
    let keep = keep_ranges(&remove, duration);
    let ext = dest.extension().and_then(|e| e.to_str()).unwrap_or("mkv").to_string();
    std::fs::create_dir_all(work).map_err(|e| format!("Arbeitsordner: {e}"))?;

    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-y", "-hide_banner", "-nostdin", "-loglevel", "error"]);
    // je Teil: direkt oder (bei Schnitten) ueber eine concat-Liste mit inpoint/outpoint
    for (i, p) in parts.iter().enumerate() {
        if remove.is_empty() {
            cmd.arg("-i").arg(&p.path);
        } else {
            let mut list = String::from("ffconcat version 1.0\n");
            for (a, b) in &keep {
                list.push_str(&format!("file {}\ninpoint {a:.3}\n", concat_quote(&p.path)));
                if let Some(b) = b {
                    list.push_str(&format!("outpoint {b:.3}\n"));
                }
            }
            let lp = work.join(format!("concat{i}.txt"));
            std::fs::write(&lp, list).map_err(|e| format!("concat-Liste: {e}"))?;
            cmd.args(["-f", "concat", "-safe", "0", "-i"]).arg(&lp);
        }
    }
    // Kapitel fuer markierte Segmente (in der Zeitachse der geschnittenen Datei)
    let mut chapters: Vec<(f64, f64, String)> = Vec::new();
    for s in &marked {
        let (a, b) = (map_time(s.start, &remove), map_time(s.end.min(if duration > 0.0 { duration } else { f64::MAX }), &remove));
        if b - a > 0.5 {
            chapters.push((a, b, category_label(&s.category).to_string()));
        }
    }
    chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
    let with_chapters = !chapters.is_empty() && matches!(ext.as_str(), "mkv" | "mp4" | "m4a");
    let meta_idx = parts.len();
    if with_chapters {
        let total = if duration > 0.0 { map_time(duration, &remove) } else { chapters.last().map_or(0.0, |c| c.1) };
        let mut meta = String::from(";FFMETADATA1\n");
        // Luecken als "Inhalt", damit Player die Kapitel sauber durchnavigieren koennen
        let mut pos = 0.0;
        let mut entries = Vec::new();
        for (a, b, t) in &chapters {
            if *a - pos > 1.0 {
                entries.push((pos, *a, "Inhalt".to_string()));
            }
            entries.push((a.max(pos), *b, t.clone()));
            pos = *b;
        }
        if total - pos > 1.0 {
            entries.push((pos, total, "Inhalt".to_string()));
        }
        for (a, b, t) in entries {
            meta.push_str(&format!(
                "[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle={}\n",
                (a * 1000.0) as u64,
                (b * 1000.0) as u64,
                ffmeta_escape(&t)
            ));
        }
        let mp = work.join("chapters.txt");
        std::fs::write(&mp, meta).map_err(|e| format!("Kapitel: {e}"))?;
        cmd.args(["-f", "ffmetadata", "-i"]).arg(&mp);
    }
    let audio_only = quality.is_audio();
    for i in 0..parts.len() {
        if audio_only {
            cmd.args(["-map", &format!("{i}:a")]);
        } else {
            cmd.args(["-map", &i.to_string()]);
        }
    }
    if with_chapters {
        cmd.args(["-map_chapters", &meta_idx.to_string()]);
    } else {
        cmd.args(["-map_chapters", "-1"]);
    }
    cmd.args(["-map_metadata", "-1", "-metadata"]).arg(format!("title={info_title}"));
    if quality == Quality::AudioMp3 {
        cmd.args(["-vn", "-c:a", "libmp3lame", "-q:a", "2"]);
    } else {
        cmd.args(["-c", "copy"]);
    }
    if ext == "mp4" || ext == "m4a" {
        // Opus/VP9 in MP4 sind bei aelteren ffmpeg als "experimentell" markiert
        cmd.args(["-strict", "experimental"]);
    }
    let tmp = work.join(format!("ausgabe.{ext}"));
    cmd.args(["-f", muxer(&ext)]).arg(&tmp);
    let out = cmd.output().map_err(|e| format!("ffmpeg nicht startbar ({}): {e}", ffmpeg.display()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = last[last.len().saturating_sub(3)..].join(" | ");
        return Err(format!("ffmpeg-Fehler ({}): {tail}", out.status));
    }
    move_file(&tmp, dest)?;
    let removed: f64 = remove.iter().map(|(a, b)| b - a).sum();
    let mut note = String::new();
    if !remove.is_empty() {
        note.push_str(&format!("{} Segment(e) geschnitten ({})", remove.len(), fmt_secs(removed)));
    }
    if with_chapters {
        if !note.is_empty() {
            note.push_str(", ");
        }
        note.push_str(&format!("{} als Kapitel markiert", chapters.len()));
    }
    Ok(PostResult { path: dest.to_path_buf(), removed, sb_note: note, cuts: remove })
}

/// Umbenennen, bei anderem Dateisystem kopieren
pub fn move_file(from: &Path, to: &Path) -> Result<(), String> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to).map_err(|e| format!("Datei nach {} kopieren: {e}", to.display()))?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

pub fn fmt_secs(s: f64) -> String {
    let s = s.round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Dateiname aus dem Titel (ohne verbotene Zeichen, nicht zu lang)
pub fn file_title(title: &str) -> String {
    let t: String = title
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control() { '_' } else { c })
        .collect();
    let t = t.trim().trim_start_matches('.').to_string();
    let t: String = t.chars().take(150).collect();
    if t.is_empty() { "Video".into() } else { t }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_search_results() {
        let id = "UCsBjURrPoezykLs9EqgamOA";
        let v = serde_json::json!({"channels": [
            {"url": format!("https://www.youtube.com/channel/{id}"), "name": "Fireship", "subscribers": 4_120_000, "verified": true},
            {"url": format!("https://www.youtube.com/channel/{id}"), "name": "Klein", "subscribers": -1, "verified": false},
            {"url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ", "name": "Ein Video"}, null]});
        let c = parse_channels(&v).unwrap();
        assert_eq!(c.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.about.as_str())).collect::<Vec<_>>(),
            [(id, "Fireship", "Bestätigt · 4,1 Mio. Abonnenten"), (id, "Klein", "")]);
        assert_eq!(parse_channels(&serde_json::json!({"channels": []})), Ok(vec![]));
        assert_eq!(parse_channels(&serde_json::json!({"ok": false, "error": "kein Netz"})), Err("kein Netz".into()));
        assert_eq!([950, 12_045, 21_400_000, 3_000_000].map(short_count), ["950", "12.045", "21,4 Mio.", "3 Mio."]);
    }

    #[test]
    fn urls() {
        for u in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ",
            "https://m.youtube.com/shorts/abc",
            "https://music.youtube.com/watch?v=x",
            "https://soundcloud.com/a/b",
            "https://artist.bandcamp.com/track/x",
        ] {
            assert!(is_video_url(u), "{u}");
        }
        for u in ["https://example.com/a.zip", "https://notyoutube.com/x", "ftp://h/youtube.com"] {
            assert!(!is_video_url(u), "{u}");
        }
    }

    #[test]
    fn ranges() {
        let r = merge_ranges(vec![(10.0, 20.0), (15.0, 30.0), (50.0, 60.0), (95.0, 120.0)], 100.0);
        assert_eq!(r, vec![(10.0, 30.0), (50.0, 60.0), (95.0, 100.0)]);
        let k = keep_ranges(&r, 100.0);
        assert_eq!(k, vec![(0.0, Some(10.0)), (30.0, Some(50.0)), (60.0, Some(95.0))]);
        assert_eq!(keep_ranges(&[(0.0, 5.0)], 0.0), vec![(5.0, None)]);
        assert!((map_time(70.0, &r) - 40.0).abs() < 1e-9);
        assert!((map_time(25.0, &r) - 10.0).abs() < 1e-9);
        assert_eq!([5.0, 10.0, 29.0, 30.0].map(|t| to_original(t, &r)), [5.0, 30.0, 49.0, 60.0]);
    }

    #[test]
    fn parse() {
        let j = r#"[{"videoID":"abc","segments":[{"category":"sponsor","actionType":"skip","segment":[5,9]},
            {"category":"poi_highlight","actionType":"poi","segment":[3,3]}]},
            {"videoID":"other","segments":[{"category":"sponsor","actionType":"skip","segment":[1,2]}]}]"#;
        let s = parse_segments(&serde_json::from_str(j).unwrap(), "abc");
        assert_eq!(s, vec![Segment { category: "sponsor".into(), start: 5.0, end: 9.0 }]);
        let e = parse_extract(r#"{"ok":false,"unsupported":true,"error":"x"}"#);
        assert!(matches!(e, Err(ExtractError::Unsupported)));
        let i = parse_extract(r#"{"ok":true,"service":"YouTube","id":"a","title":"T","duration":10,
            "streams":[{"kind":"video","url":"u","ext":"webm","label":"1080p vp9"}]}"#).unwrap();
        assert!(i.is_youtube());
        assert_eq!(file_title("a/b: c?"), "a_b_ c_");
    }
    /// Netz: cargo test -- --ignored sponsorblock_live
    #[test]
    #[ignore]
    fn sponsorblock_live() {
        crate::install_tls_provider();
        let s = sponsor_segments("PYQp398frto", &["sponsor", "selfpromo"]).unwrap();
        eprintln!("{s:?}");
        assert!(s.iter().any(|x| x.category == "sponsor"));
        assert!(sponsor_segments("dQw4w9WgXcQ", &["sponsor"]).is_ok());
    }

    /// Echter ffmpeg-Lauf (wird uebersprungen, wenn kein ffmpeg installiert ist)
    #[test]
    fn ffmpeg_cut_and_merge() {
        let ff = Path::new("ffmpeg");
        if Command::new(ff).arg("-version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join("ferrodl-video-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let v = dir.join("v.webm");
        let a = dir.join("a.webm");
        let gen = |args: &[&str], out: &Path| {
            let ok = Command::new(ff).args(["-y", "-loglevel", "error"]).args(args).arg(out).status().unwrap();
            assert!(ok.success());
        };
        gen(&["-f", "lavfi", "-i", "testsrc=size=320x180:rate=25:duration=60", "-c:v", "libvpx-vp9", "-g", "50", "-deadline", "realtime", "-cpu-used", "8", "-b:v", "200k"], &v);
        gen(&["-f", "lavfi", "-i", "sine=frequency=440:duration=60", "-c:a", "libopus"], &a);
        let parts = vec![
            PartFile { kind: "video".into(), path: v, ext: "webm".into() },
            PartFile { kind: "audio".into(), path: a, ext: "webm".into() },
        ];
        let segs = vec![
            Segment { category: "sponsor".into(), start: 10.0, end: 20.0 },
            Segment { category: "selfpromo".into(), start: 18.0, end: 24.0 },
            Segment { category: "intro".into(), start: 40.0, end: 44.0 },
        ];
        let settings = VideoSettings::default();
        for (container, ext) in [(Container::Mkv, "mkv"), (Container::Mp4, "mp4")] {
            let dest = dir.join(format!("out.{ext}"));
            let r = postprocess(ff, &parts, "Test \"Titel\"", 60.0, &segs, &settings, Quality::Best, &dir.join("work"), &dest)
                .unwrap_or_else(|e| panic!("{container:?}: {e}"));
            assert_eq!(r.cuts.len(), 1);
            assert!((r.removed - 14.0).abs() < 1e-6);
            let probe = Command::new("ffprobe")
                .args(["-v", "error", "-show_entries", "format=duration:chapter=start_time", "-of", "csv=p=0"])
                .arg(&dest)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&probe.stdout).to_string();
            eprintln!("{ext}: {text}");
            let dur: f64 = text.lines().last().unwrap().trim().parse().unwrap();
            // 60 s - 14 s geschnitten, Schnitt an Keyframes: +- 2 s
            assert!((dur - 46.0).abs() < 2.0, "{ext}: Dauer {dur}");
            assert!(text.lines().count() >= 3, "{ext}: Kapitel fehlen: {text}");
        }
        // Nur Audio, MP3 (falls libmp3lame vorhanden)
        let dest = dir.join("out.mp3");
        let audio = vec![parts[1].clone()];
        if let Err(e) = postprocess(ff, &audio, "T", 60.0, &segs, &settings, Quality::AudioMp3, &dir.join("work"), &dest) {
            assert!(e.contains("mp3"), "{e}");
        }
        let dest = dir.join("out.opus");
        postprocess(ff, &audio, "T", 60.0, &[], &settings, Quality::AudioBest, &dir.join("work"), &dest).unwrap();
        assert!(dest.exists());
    }
}
