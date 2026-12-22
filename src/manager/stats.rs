//! Statistikseite: rechnet wie Hyperbolic (dort src/stats.rs), aber aus den Eintraegen der
//! Sync-Ablage. Mit Sync ist das die Summe ueber alle Geraete.
use super::history::now_secs;
use crate::sync::Store;
use serde_json::Value;
use std::collections::BTreeMap;

pub const KINDS: [&str; 4] = ["download", "sponsor", "stream", "totals"];
const MONTH: u64 = 30 * 86_400;
const RECENT: usize = 15;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub label: String,
    pub value: String,
    pub hint: String,
}

/// Balken (`share` 0..1) oder Zeile ohne Balken (`share` negativ)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bar {
    pub label: String,
    pub value: String,
    pub hint: String,
    pub share: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub title: String,
    pub cards: Vec<Card>,
    pub bars: Vec<Bar>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatsView {
    /// Gesparte Zeit (leer = noch keine Statistik)
    pub saved: String,
    pub saved_hint: String,
    pub sections: Vec<Section>,
}

fn num(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.0)
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn segments(v: &Value) -> impl Iterator<Item = &Value> {
    v["segments"].as_array().into_iter().flatten()
}

/// Dauer der Segmente mit dieser Aktion; Ueberlappungen zaehlen einmal
fn seconds(v: &Value, action: &str) -> f64 {
    let mut iv: Vec<(f64, f64)> = segments(v).filter(|s| s["action"] == action).map(|s| (num(s, "start"), num(s, "end"))).collect();
    iv.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut total, mut until) = (0.0, f64::MIN);
    for (s, e) in iv {
        total += (e - s.max(until)).max(0.0);
        until = until.max(e);
    }
    total
}

pub fn duration(secs: f64) -> String {
    let s = secs.round() as u64;
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

fn bytes(b: f64) -> String {
    let (v, unit) = match b {
        b if b >= 1e12 => (b / 1e12, "TB"),
        b if b >= 1e9 => (b / 1e9, "GB"),
        b if b >= 1e6 => (b / 1e6, "MB"),
        b => (b / 1e3, "KB"),
    };
    let s = if v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{} {unit}", s.replace('.', ","))
}

fn date(ts: u64) -> String {
    let z = (ts / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:02}.{m:02}.{}", doy - (153 * mp + 2) / 5 + 1, yoe + era * 400 + i64::from(m <= 2))
}

fn card(label: &str, value: String, hint: String) -> Card {
    Card { label: label.into(), value, hint }
}

pub fn view(store: &Store) -> StatsView {
    let month_ago = now_secs().saturating_sub(MONTH);
    let mut sections = Vec::new();

    // ---- Downloads (Summen aus alten Versionen haben keine Laenge und kein Datum)
    let (mut count, mut length, mut size, mut first) = (0u64, 0.0, 0.0, None::<u64>);
    let (mut m_count, mut m_length, mut m_size) = (0u64, 0.0, 0.0);
    let mut sites: BTreeMap<&str, (u64, f64)> = BTreeMap::new();
    for d in store.all("download").map(|(_, e)| &e.data) {
        let (at, len, b) = (num(d, "timestamp") as u64, num(d, "duration"), num(d, "bytes"));
        (count, length, size) = (count + 1, length + len, size + b);
        first = Some(first.map_or(at, |f| f.min(at)));
        if at >= month_ago {
            (m_count, m_length, m_size) = (m_count + 1, m_length + len, m_size + b);
        }
        let site = sites.entry(Some(text(d, "site")).filter(|s| !s.is_empty()).unwrap_or("Sonstige")).or_default();
        (site.0, site.1) = (site.0 + 1, site.1 + b);
    }
    let mut cats: BTreeMap<&str, f64> = BTreeMap::new();
    let (mut removed, mut skipped, mut marked) = (0.0, 0.0, 0.0);
    for t in store.all("totals").map(|(_, e)| &e.data) {
        count += num(t, "videos") as u64;
        size += num(t, "bytes");
        removed += num(t, "saved");
        for (c, s) in t["by_category"].as_object().into_iter().flatten() {
            *cats.entry(c).or_default() += s.as_f64().unwrap_or(0.0);
        }
    }
    if count > 0 {
        let mut by_size: Vec<_> = sites.into_iter().collect();
        by_size.sort_by(|a, b| b.1 .1.total_cmp(&a.1 .1));
        let max = by_size.first().map_or(1.0, |s| s.1 .1).max(1.0);
        sections.push(Section {
            title: "Downloads".into(),
            cards: vec![
                card("Videos", count.to_string(), first.map(|f| format!("seit {}", date(f))).unwrap_or_default()),
                card("Gesamtlänge", duration(length), if store.all("totals").next().is_some() { "ohne ältere Downloads".into() } else { String::new() }),
                card("Datenmenge", bytes(size), format!("Ø {} pro Video", bytes(size / count as f64))),
                card("Letzte 30 Tage", bytes(m_size), format!("{m_count} Videos · {}", duration(m_length))),
            ],
            bars: if by_size.len() < 2 { Vec::new() } else {
                by_size.iter().map(|(s, (n, b))| Bar { label: format!("{s} ({n})"), value: bytes(*b), hint: String::new(), share: (b / max) as f32 }).collect()
            },
        });
    }

    // ---- Gestreamt
    let streams: Vec<&Value> = store.all("stream").map(|(_, e)| &e.data).collect();
    if !streams.is_empty() {
        sections.push(Section {
            title: "Gestreamt".into(),
            cards: vec![
                card("Videos", streams.len().to_string(), String::new()),
                card("Geschaut", duration(streams.iter().map(|s| num(s, "watched")).sum()), String::new()),
                card("Datenmenge", bytes(streams.iter().map(|s| num(s, "bytes")).sum()), String::new()),
            ],
            bars: Vec::new(),
        });
    }

    // ---- SponsorBlock
    let entries = store.all("sponsor").map(|(_, e)| (&e.data, false));
    let entries: Vec<(&Value, bool)> = entries.chain(streams.iter().filter(|s| s["sponsorblock"] == true).map(|s| (*s, true))).collect();
    let (mut with, mut segs, mut total, mut known, mut month) = (0usize, 0usize, 0.0, 0.0, 0.0);
    let mut recent = Vec::new();
    for (e, streamed) in &entries {
        let (r, m, n) = (seconds(e, "Remove"), seconds(e, "Mark"), segments(e).count());
        *if *streamed { &mut skipped } else { &mut removed } += r;
        marked += m;
        known += r + m;
        with += (n > 0) as usize;
        segs += n;
        total += num(e, "duration");
        let at = num(e, "timestamp") as u64;
        if at >= month_ago {
            month += r + m;
        }
        for s in segments(e) {
            *cats.entry(text(s, "category")).or_default() += num(s, "end") - num(s, "start");
        }
        if n > 0 {
            let title = Some(text(e, "title")).filter(|t| !t.is_empty()).unwrap_or(text(e, "id"));
            let how = match (r > 0.0, streamed) {
                (true, true) => "übersprungen",
                (true, false) => "geschnitten",
                _ => "markiert",
            };
            recent.push((at, Bar { label: title.into(), value: duration(r + m), hint: format!("{} · {n} Segment(e) {how}", date(at)), share: -1.0 }));
        }
    }
    if !entries.is_empty() {
        let pct = |a: f64, b: f64| if b > 0.0 { a * 100.0 / b } else { 0.0 };
        sections.push(Section {
            title: "SponsorBlock".into(),
            cards: vec![
                card("Mit Segmenten", format!("{with} von {}", entries.len()), format!("{:.0} % der Videos", pct(with as f64, entries.len() as f64))),
                card("Segmente", segs.to_string(), String::new()),
                card("Anteil an Laufzeit", format!("{:.1} %", pct(known, total)).replace('.', ","), format!("von {}", duration(total))),
                card("Letzte 30 Tage", duration(month), "gespart".into()),
            ],
            bars: Vec::new(),
        });
    }
    let mut cats: Vec<_> = cats.into_iter().filter(|c| c.1 > 0.0).collect();
    if !cats.is_empty() {
        cats.sort_by(|a, b| b.1.total_cmp(&a.1));
        let max = cats[0].1;
        sections.push(Section {
            title: "Nach Kategorie".into(),
            cards: Vec::new(),
            bars: cats.iter().map(|(c, s)| Bar { label: crate::video::category_label(c).into(), value: duration(*s), hint: String::new(), share: (s / max) as f32 }).collect(),
        });
    }
    if !recent.is_empty() {
        recent.sort_by_key(|r| std::cmp::Reverse(r.0));
        recent.truncate(RECENT);
        sections.push(Section { title: "Zuletzt".into(), cards: Vec::new(), bars: recent.into_iter().map(|r| r.1).collect() });
    }
    if sections.is_empty() {
        return StatsView::default();
    }
    StatsView {
        saved: duration(removed + skipped + marked),
        saved_hint: format!("{} herausgeschnitten · {} beim Streamen übersprungen · {} als Kapitel markiert", duration(removed), duration(skipped), duration(marked)),
        sections,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Gleiche Zahlen wie im Test des Sync-Servers (overview.rs)
    #[test]
    fn numbers_add_up() {
        let seg = |a: f64, b: f64, action: &str| json!({ "category": "sponsor", "start": a, "end": b, "action": action });
        let mut s = Store::default();
        assert_eq!(view(&s), StatsView::default());
        s.seed("download", "1", json!({ "timestamp": now_secs(), "title": "A", "bytes": 100e6, "duration": 60, "site": "Youtube" }));
        s.seed("sponsor", "1", json!({ "timestamp": 5, "duration": 100, "segments": [seg(0.0, 10.0, "Remove"), seg(5.0, 15.0, "Remove"), seg(20.0, 25.0, "Mark")] }));
        s.seed("stream", "1", json!({ "timestamp": 9, "watched": 60, "duration": 100, "sponsorblock": true, "segments": [seg(0.0, 7.0, "Remove")] }));
        s.seed("totals", "handy", json!({ "videos": 3, "bytes": 50e6, "saved": 8, "by_category": { "intro": 8 } }));
        let v = view(&s);
        assert_eq!(v.saved, "35 s");
        assert_eq!(v.saved_hint, "23 s herausgeschnitten · 7 s beim Streamen übersprungen · 5 s als Kapitel markiert");
        assert_eq!(v.sections[0].cards[0].value, "4");
        assert_eq!((v.sections[0].cards[2].value.as_str(), v.sections[0].cards[3].value.as_str()), ("150 MB", "100 MB"));
        assert_eq!(v.sections[2].cards[2].value, "13,5 %");
        assert_eq!(v.sections[4].bars[0].hint, "01.01.1970 · 1 Segment(e) übersprungen");
    }
}
