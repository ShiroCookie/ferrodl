//! Abos (YouTube-Kanaele), Videoliste, "gesehen" und "Spaeter ansehen", nach dem Vorbild von
//! Hyperbolic. Neue Videos kommen aus dem oeffentlichen RSS-Feed je Kanal (~8 KB, kein Konto).
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// So viele Videos werden je Kanal behalten
const KEEP_PER_CHANNEL: usize = 60;
/// So viele Videos nennt der Feed; von der Kanalseite nicht mehr, aeltere wuerden als neu gelten
const FEED_VIDEOS: usize = 15;
const MAX_FEED: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Channel {
    /// "UC…"
    pub id: String,
    pub name: String,
    /// Videos mit diesen Woertern im Titel ausblenden (kommt aus Hyperbolic)
    pub hide_words: String,
    /// letzter Abruf fehlgeschlagen
    #[serde(skip)]
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub channel: String,
    /// Unix-Sekunden
    pub published: u64,
    /// `published` ist nur ungefaehr (von der Kanalseite statt aus dem Feed)
    pub about: bool,
    /// seit wann in der Liste; 0 = war beim Abonnieren schon da (nicht "neu")
    pub added: u64,
    pub seen: bool,
    /// Sekunden, 0 = unbekannt (der Feed nennt keine Dauer)
    pub length: u64,
}

/// Ergebnis eines Abrufs
pub struct Fetched {
    pub name: String,
    pub videos: Vec<Video>,
    /// Video-ID -> Sekunden, auch fuer aeltere Videos
    pub lengths: HashMap<String, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Later {
    /// YouTube-ID oder Adresse
    pub key: String,
    pub title: String,
    pub channel: String,
    /// Sekunden, 0 = unbekannt
    pub length: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub channels: Vec<Channel>,
    /// neueste zuerst
    pub videos: Vec<Video>,
    pub later: Vec<Later>,
    pub last_refresh: u64,
    pub last_visit: u64,
    pub hide_seen: bool,
}

impl Channel {
    /// Eintrag fuer den Sync
    pub fn record(&self) -> serde_json::Value {
        serde_json::json!({
            "url": format!("https://www.youtube.com/channel/{}/videos", self.id),
            "name": self.name, "channel_id": self.id, "hide_words": self.hide_words,
        })
    }
}

impl Later {
    pub fn record(&self) -> serde_json::Value {
        serde_json::json!({ "url": url_of(&self.key), "title": self.title, "channel": self.channel, "duration": self.length as f64 })
    }
}

impl Store {
    pub fn set_hide_words(&mut self, id: &str, words: &str) {
        if let Some(c) = self.channels.iter_mut().find(|c| c.id == id) {
            c.hide_words = words.into();
        }
    }

    /// Kanal-ID -> ausgeblendete Woerter (klein geschrieben)
    pub fn hidden_words(&self) -> HashMap<&str, Vec<String>> {
        let words = |c: &Channel| c.hide_words.split(',').map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).collect::<Vec<_>>();
        self.channels.iter().map(|c| (c.id.as_str(), words(c))).filter(|(_, w)| !w.is_empty()).collect()
    }

    /// Kanal aufnehmen; `false`, wenn er schon da ist
    pub fn add_channel(&mut self, id: &str, name: &str) -> bool {
        if self.channels.iter().any(|c| c.id == id) {
            return false;
        }
        self.channels.push(Channel { id: id.into(), name: name.into(), ..Default::default() });
        self.sort_channels();
        true
    }

    pub fn sort_channels(&mut self) {
        self.channels.sort_by_key(|c| c.name.to_lowercase());
    }

    pub fn remove_channel(&mut self, id: &str) {
        self.channels.retain(|c| c.id != id);
        self.videos.retain(|v| v.channel != id);
    }

    /// Feed eines Kanals einarbeiten, "gesehen" bleibt erhalten
    pub fn merge(&mut self, channel: &str, fetched: Vec<Video>, now: u64) {
        let first = !self.videos.iter().any(|v| v.channel == channel);
        for f in fetched {
            match self.videos.iter_mut().find(|v| v.id == f.id) {
                Some(v) => {
                    v.title = f.title;
                    // genaue Zeit vor ungefaehrer; die ungefaehre liegt nie viel zu frueh
                    if !f.about {
                        (v.published, v.about) = (f.published, false);
                    } else if v.about {
                        v.published = v.published.min(f.published);
                    }
                }
                None => self.videos.push(Video { channel: channel.into(), added: if first { 0 } else { now }, ..f }),
            }
        }
        self.videos.sort_by_key(|v| std::cmp::Reverse(v.published));
        let mut n = 0;
        self.videos.retain(|v| {
            n += (v.channel == channel) as usize;
            v.channel != channel || n <= KEEP_PER_CHANNEL
        });
    }

    pub fn set_lengths(&mut self, lengths: &HashMap<String, u64>) {
        for v in &mut self.videos {
            if let Some(l) = lengths.get(&v.id) {
                v.length = *l;
            }
        }
    }

    pub fn is_new(&self, v: &Video) -> bool {
        !v.seen && v.added > self.last_visit
    }

    /// Gesehen = auch von der Merkliste erledigt
    pub fn set_seen(&mut self, key: &str, seen: bool) {
        if let Some(v) = self.videos.iter_mut().find(|v| v.id == key) {
            v.seen = seen;
        }
        if seen {
            self.later.retain(|l| l.key != key);
        }
    }

    pub fn is_later(&self, key: &str) -> bool {
        self.later.iter().any(|l| l.key == key)
    }

    pub fn channel_name(&self, id: &str) -> &str {
        self.channels.iter().find(|c| c.id == id).map_or("", |c| &c.name)
    }
}

pub fn matches_search(title: &str, channel: &str, search: &str) -> bool {
    let hay = format!("{title} {channel}").to_lowercase();
    search.to_lowercase().split_whitespace().all(|w| hay.contains(w))
}

// ---------------------------------------------------------------- Links

/// Pfad eines YouTube-Links (ohne Abfrage) und die Abfrage
fn youtube_path(url: &str) -> Option<(&str, &str, &str)> {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    let (host, path) = rest.split_once('/')?;
    let host = host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("music.");
    if !matches!(host, "youtube.com" | "youtu.be" | "youtube-nocookie.com") {
        return None;
    }
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    Some((host, path.trim_end_matches('/'), query))
}

fn is_video_id(s: &str) -> bool {
    s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn is_channel_id(s: &str) -> bool {
    s.len() == 24 && s.starts_with("UC") && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn youtube_id(url: &str) -> Option<String> {
    let (host, path, query) = youtube_path(url)?;
    let id = if host == "youtu.be" {
        path.split('/').next()?
    } else if path == "watch" {
        query.split('&').find_map(|p| p.strip_prefix("v="))?
    } else {
        let (kind, rest) = path.split_once('/')?;
        matches!(kind, "shorts" | "live" | "embed").then(|| rest.split('/').next().unwrap_or(""))?
    };
    is_video_id(id).then(|| id.to_string())
}

/// Schluessel eines Videos: YouTube-ID, sonst die Adresse
pub fn key_of(url: &str) -> String {
    youtube_id(url).unwrap_or_else(|| url.to_string())
}

pub fn url_of(key: &str) -> String {
    if is_video_id(key) { format!("https://www.youtube.com/watch?v={key}") } else { key.to_string() }
}

/// Link auf einen Kanal? Dann bereinigt (ohne Tab wie /videos und ohne Abfrage). "@name" geht auch.
pub fn channel_url(text: &str) -> Option<String> {
    let t = text.trim();
    if t.starts_with('@') && t.len() > 1 && !t.contains(|c: char| c.is_whitespace() || c == '/') {
        return Some(format!("https://www.youtube.com/{t}"));
    }
    if is_channel_id(t) {
        return Some(format!("https://www.youtube.com/channel/{t}"));
    }
    let (host, path, _) = youtube_path(t)?;
    if host != "youtube.com" {
        return None;
    }
    let mut seg = path.split('/');
    let first = seg.next()?;
    if first.len() > 1 && first.starts_with('@') {
        return Some(format!("https://www.youtube.com/{first}"));
    }
    let name = seg.next().filter(|n| !n.is_empty())?;
    matches!(first, "channel" | "c" | "user").then(|| format!("https://www.youtube.com/{first}/{name}"))
}

/// Eingabe ist ein Link (auch ohne https), kein Suchwort. "AC/DC" ist keiner.
pub fn is_link(text: &str) -> bool {
    let t = text.trim();
    t.contains("://") || (!t.contains(char::is_whitespace) && youtube_path(t).is_some())
}

pub fn channel_id_in(url: &str) -> Option<String> {
    let (_, path, _) = youtube_path(url)?;
    let id = path.strip_prefix("channel/")?.split('/').next()?;
    is_channel_id(id).then(|| id.to_string())
}

// ---------------------------------------------------------------- Import

/// Abo-Liste als CSV (Export aus Hyperbolic oder Google Takeout). Spaltennamen sind je nach
/// Sprache verschieden, deshalb zaehlt nur der Inhalt. Rueckgabe: (Kanal-ID oder Link, Name)
pub fn parse_csv(text: &str) -> Vec<(String, String)> {
    csv_rows(text.trim_start_matches('\u{feff}'))
        .into_iter()
        .filter_map(|row| {
            let row: Vec<&str> = row.iter().map(|f| f.trim()).filter(|f| !f.is_empty()).collect();
            let link = row.iter().find_map(|f| channel_url(f).filter(|_| f.contains("://")));
            let id = row.iter().find(|f| is_channel_id(f)).map(|f| f.to_string()).or_else(|| channel_id_in(link.as_deref()?));
            let name = row.iter().rfind(|f| !f.contains("://") && !is_channel_id(f)).unwrap_or(&"");
            Some((id.or(link)?, name.to_string()))
        })
        .collect()
}

fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut field, mut quoted) = (vec![], vec![], String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if field.is_empty() => quoted = true,
            ',' if !quoted => row.push(std::mem::take(&mut field)),
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            '\r' if !quoted => {}
            c => field.push(c),
        }
    }
    row.push(field);
    rows.push(row);
    rows
}

// ---------------------------------------------------------------- Feed

/// Kanal-Feed holen: (Kanalname, Videos). Die Playlist "UULF…" enthaelt nur normale Videos,
/// also keine Shorts, Livestreams oder Videos nur fuer Mitglieder.
/// `known`: Videos, deren Dauer schon bekannt ist. Nur fuer andere wird auch die (groessere)
/// Kanalseite geladen.
pub fn fetch(channel: &str, known: &HashSet<String>) -> Result<Fetched, String> {
    let page = || parse_page(&crate::video::channel_json("channelVideos", "videos", channel).ok()?).filter(|(_, l)| !l.is_empty());
    let lengths = |list: &[Video]| list.iter().filter(|v| v.length > 0).map(|v| (v.id.clone(), v.length)).collect();
    match fetch_feed(channel) {
        Ok((name, videos)) => {
            let missing = videos.iter().any(|v| !known.contains(&v.id));
            let lengths = missing.then(page).flatten().map(|(_, l)| lengths(&l)).unwrap_or_default();
            Ok(Fetched { name, videos, lengths })
        }
        // YouTubes Feed antwortet zeitweise nur mit 503: dann alles von der Kanalseite
        Err(e) => {
            let (name, mut videos) = page().ok_or(e)?;
            let lengths = lengths(&videos);
            videos.truncate(FEED_VIDEOS);
            Ok(Fetched { name, videos, lengths })
        }
    }
}

/// Antwort von VideoExtractor.channelVideos, neueste zuerst
fn parse_page(v: &serde_json::Value) -> Option<(String, Vec<Video>)> {
    let list = v["videos"].as_array()?;
    let videos = list.iter().enumerate().filter_map(|(i, e)| {
        Some(Video {
            id: youtube_id(e["url"].as_str()?)?,
            title: e["title"].as_str()?.to_string(),
            // oft ist nur der Tag bekannt: Sekunden halten die Reihenfolge
            published: e["published"].as_u64()? + (list.len() - i) as u64,
            about: true,
            length: e["length"].as_u64().unwrap_or(0),
            ..Default::default()
        })
    });
    Some((v["name"].as_str().unwrap_or_default().to_string(), videos.collect()))
}

fn fetch_feed(channel: &str) -> Result<(String, Vec<Video>), String> {
    let base = "https://www.youtube.com/feeds/videos.xml";
    let videos = get(&format!("{base}?playlist_id=UULF{}", channel.trim_start_matches("UC")))?;
    if let Some(xml) = videos {
        return Ok(parse_feed(&xml));
    }
    // Kein normales Video vorhanden: dann wenigstens Name und ob es den Kanal gibt
    let xml = get(&format!("{base}?channel_id={channel}"))?.ok_or("Kanal nicht gefunden")?;
    Ok((parse_feed(&xml).0, Vec::new()))
}

/// None = 404
fn get(url: &str) -> Result<Option<String>, String> {
    let mut last = String::new();
    for attempt in 0..2 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        let r = ureq::get(url)
            .config()
            .timeout_global(Some(std::time::Duration::from_secs(20)))
            .http_status_as_error(false)
            .build()
            .call();
        match r {
            Ok(r) if r.status() == 404 => return Ok(None),
            Ok(r) if r.status().is_success() => {
                match r.into_body().into_with_config().limit(MAX_FEED).read_to_string() {
                    Ok(t) => return Ok(Some(t)),
                    Err(e) => last = e.to_string(),
                }
            }
            Ok(r) => last = format!("YouTube antwortet mit HTTP {}", r.status().as_u16()),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
    let end = xml[start..].find(&format!("</{name}>"))?;
    Some(&xml[start..start + end])
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let e = &rest[1..end];
        let c = match e {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => e
                .strip_prefix('#')
                .and_then(|n| n.strip_prefix('x').map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok()))
                .and_then(char::from_u32),
        };
        match c {
            Some(c) => out.push(c),
            None => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out + rest
}

fn parse_feed(xml: &str) -> (String, Vec<Video>) {
    let mut parts = xml.split("<entry>");
    let head = parts.next().unwrap_or("");
    let name = tag(head, "author").and_then(|a| tag(a, "name")).or_else(|| tag(head, "title")).map(unescape).unwrap_or_default();
    let videos = parts
        .filter_map(|e| {
            let id = tag(e, "yt:videoId")?;
            Some(Video {
                id: is_video_id(id).then(|| id.to_string())?,
                title: unescape(tag(e, "title")?),
                published: parse_time(tag(e, "published")?)?,
                ..Default::default()
            })
        })
        .collect();
    (name, videos)
}

/// "2026-12-22T17:00:15+00:00" (YouTube liefert immer UTC) -> Unix-Sekunden
fn parse_time(s: &str) -> Option<u64> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    // Tage seit 1970 (Jahr beginnt im Maerz, dann liegt der Schalttag am Ende)
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468;
    u64::try_from(days * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?).ok()
}

pub fn relative(ts: u64, now: u64) -> String {
    let s = now.saturating_sub(ts);
    let unit = |n: u64, one: &str, many: &str| format!("vor {n} {}", if n == 1 { one } else { many });
    match s {
        0..=59 => "gerade eben".into(),
        60..=3599 => format!("vor {} Min.", s / 60),
        3600..=86_399 => format!("vor {} Std.", s / 3600),
        86_400..=1_209_599 => unit(s / 86_400, "Tag", "Tagen"),
        1_209_600..=5_183_999 => unit(s / 604_800, "Woche", "Wochen"),
        5_184_000..=31_535_999 => unit(s / 2_592_000, "Monat", "Monaten"),
        _ => unit(s / 31_536_000, "Jahr", "Jahren"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const UC: &str = "UC_x5XG1OV2P6uZZ5FSM9Ttw";

    #[test]
    fn links() {
        for u in ["https://youtu.be/dQw4w9WgXcQ?si=x", "https://www.youtube.com/watch?list=1&v=dQw4w9WgXcQ&t=3",
            "https://m.youtube.com/shorts/dQw4w9WgXcQ", "https://www.youtube.com/live/dQw4w9WgXcQ?feature=share"] {
            assert_eq!(youtube_id(u).as_deref(), Some("dQw4w9WgXcQ"), "{u}");
            assert_eq!(channel_url(u), None, "{u}");
        }
        assert_eq!(youtube_id("https://example.com/watch?v=dQw4w9WgXcQ"), None);
        assert_eq!(channel_url("https://youtube.com/@Test/videos?si=1").as_deref(), Some("https://www.youtube.com/@Test"));
        assert_eq!(channel_url("@Test").as_deref(), Some("https://www.youtube.com/@Test"));
        assert_eq!(channel_url("https://www.youtube.com/playlist?list=PL1"), None);
        for (t, link) in [("veritasium", false), ("AC/DC", false), ("zwei Worte", false), ("youtube.com/watch?v=x", true), ("https://example.com", true)] {
            assert_eq!((channel_url(t), is_link(t)), (None, link), "{t}");
        }
        assert_eq!(channel_id_in(&channel_url(&format!("https://www.youtube.com/channel/{UC}/about")).unwrap()).as_deref(), Some(UC));
    }

    #[test]
    fn csv() {
        // Takeout (deutsch, Anfuehrungszeichen) und Hyperbolic-Export (mit /videos, auch ohne ID)
        let t = format!("\u{feff}Kanal-ID,Kanal-URL,Kanaltitel\r\n{UC},http://www.youtube.com/channel/{UC},\"Meier, \"\"Max\"\"\"\r\n\r\n");
        assert_eq!(parse_csv(&t), [(UC.to_string(), "Meier, \"Max\"".to_string())]);
        let h = "Channel Id,Channel Url,Channel Title\n,https://www.youtube.com/@test/videos,Test\n,https://x.de/feed.xml,Feed\n";
        assert_eq!(parse_csv(h), [("https://www.youtube.com/@test".to_string(), "Test".to_string())]);
    }

    #[test]
    fn feed() {
        let xml = "<feed><title>Videos</title><author>\n<name>A &amp; B</name></author><entry><yt:videoId>dQw4w9WgXcQ</yt:videoId>\
            <title>Was &#39;ist&#x27; das &lt;3 &unbekannt; & so</title><published>2026-12-22T17:00:15+00:00</published></entry>\
            <entry><yt:videoId>../../etc/x</yt:videoId><title>b</title><published>2026-12-22T17:00:15+00:00</published></entry></feed>";
        let (name, v) = parse_feed(xml);
        assert_eq!((name.as_str(), v.len()), ("A & B", 1));
        assert_eq!(v[0].title, "Was 'ist' das <3 &unbekannt; & so");
        assert_eq!(v[0].published, 1_797_958_815);
        assert_eq!(parse_time("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(parse_time("2024-02-29T00:00:00Z"), Some(1_709_164_800));
    }

    #[test]
    fn merge_seen_new_later() {
        let v = |id: &str, p| Video { id: id.into(), title: id.into(), published: p, ..Default::default() };
        let mut s = Store::default();
        assert!(s.add_channel(UC, "K") && !s.add_channel(UC, "K"));
        s.merge(UC, vec![v("a", 10), v("b", 20)], 100);
        assert!(!s.videos.iter().any(|v| s.is_new(v)), "Bestand beim Abonnieren ist nicht neu");
        s.later.push(Later { key: "a".into(), ..Default::default() });
        s.set_seen("a", true);
        assert!(!s.is_later("a"));
        s.merge(UC, vec![v("a", 10), v("c", 30)], 200);
        assert_eq!(s.videos.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["c", "b", "a"]);
        assert!(s.videos[2].seen && s.is_new(&s.videos[0]) && !s.is_new(&s.videos[1]));
        s.merge(UC, (0..80).map(|i| v(&format!("x{i}"), 100 + i)).collect(), 300);
        assert_eq!(s.videos.len(), KEEP_PER_CHANNEL);
        s.remove_channel(UC);
        assert!(s.videos.is_empty() && s.channels.is_empty());
        assert!(matches_search("Rust lernen", "Kanal X", "kanal rust") && !matches_search("a", "b", "c"));
    }

    #[test]
    fn channel_page_as_fallback() {
        let url = |id: &str| format!("https://www.youtube.com/watch?v={id}");
        let page = |t: u64| serde_json::json!({ "name": "Kanal", "videos": [
            { "url": url("bbbbbbbbbbb"), "title": "B", "published": t, "length": 754 }, { "url": url("aaaaaaaaaaa"), "title": "A", "published": t, "length": -1 },
            { "url": "https://example.com", "title": "x", "published": t }, { "title": 5 }] });
        let ids = |s: &Store| s.videos.iter().map(|v| (v.id.as_bytes()[0] as char, v.published)).collect::<Vec<_>>();
        let (name, list) = parse_page(&page(5000)).unwrap();
        assert_eq!(name, "Kanal");
        let mut s = Store::default();
        s.merge(UC, list, 9000);
        assert_eq!(ids(&s), [('b', 5004), ('a', 5003)]);
        // spaeter ungefaehrer, dann genau aus dem Feed, dann wieder ungefaehr
        s.merge(UC, parse_page(&page(6000)).unwrap().1, 9000);
        assert_eq!(ids(&s), [('b', 5004), ('a', 5003)]);
        s.merge(UC, vec![Video { id: "aaaaaaaaaaa".into(), published: 4000, ..Default::default() }], 9000);
        s.merge(UC, parse_page(&page(3000)).unwrap().1, 9000);
        assert_eq!(ids(&s), [('a', 4000), ('b', 3004)]);
        // der Feed kennt keine Dauer und darf eine bekannte nicht loeschen
        s.set_lengths(&HashMap::from([("aaaaaaaaaaa".into(), 61)]));
        s.merge(UC, vec![Video { id: "aaaaaaaaaaa".into(), published: 4000, ..Default::default() }], 9000);
        assert_eq!(s.videos.iter().map(|v| v.length).collect::<Vec<_>>(), [61, 754]);
        assert!(parse_page(&serde_json::json!({ "error": "weg" })).is_none());
    }
}
