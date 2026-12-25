//! Erkennt vor dem Start, ob der Server Range-Requests (= Multi-Verbindungs-Download) kann.

use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum RangeSupport {
    /// Server antwortet auf `Range: bytes=0-0` mit 206
    Yes,
    /// Server ignoriert Range (200) oder meldet `Accept-Ranges: none`
    No,
    /// Pruefung nicht moeglich (kein HTTP, Fehler, Timeout) – aria2 + Fallback entscheiden
    Unknown(String),
}

#[derive(Debug, Clone)]
pub struct Probe {
    pub ranges: RangeSupport,
    pub size: Option<u64>,
    /// Dateiname aus Content-Disposition oder der (weitergeleiteten) URL
    pub filename: Option<String>,
}

/// Nur http:// und https://
pub fn is_web(url: &str) -> bool {
    let scheme = url.split_once("://").map_or("", |(s, _)| s);
    scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
}

pub fn probe(url: &str, user_agent: &str) -> Probe {
    if !is_web(url) {
        return Probe { ranges: RangeSupport::Unknown("kein HTTP-Link".into()), size: None, filename: None };
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .into();
    let resp = match agent
        .get(url)
        .header("User-Agent", user_agent)
        .header("Range", "bytes=0-0")
        .header("Accept-Encoding", "identity")
        .call()
    {
        Ok(r) => r,
        Err(e) => return Probe { ranges: RangeSupport::Unknown(e.to_string()), size: None, filename: None },
    };
    let status = resp.status().as_u16();
    let header = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let filename = {
        use ureq::ResponseExt;
        header("content-disposition")
            .and_then(|cd| disposition_filename(&cd))
            .or_else(|| url_filename(&resp.get_uri().to_string()))
    };

    match status {
        206 => {
            // Content-Range: bytes 0-0/123456   (Gesamtgroesse kann auch "*" sein)
            let size = header("content-range")
                .and_then(|cr| cr.rsplit('/').next().map(str::to_owned))
                .and_then(|s| s.trim().parse().ok());
            Probe { ranges: RangeSupport::Yes, size, filename }
        }
        200 => {
            let size = header("content-length").and_then(|s| s.trim().parse().ok());
            Probe { ranges: RangeSupport::No, size, filename }
        }
        // Manche Server lehnen bytes=0-0 bei 0-Byte-Dateien ab
        416 => Probe { ranges: RangeSupport::No, size: Some(0), filename },
        s => Probe { ranges: RangeSupport::Unknown(format!("HTTP {s}")), size: None, filename },
    }
    // Antwort wird hier verworfen, der Body (bei 200 evtl. riesig) wird nicht gelesen.
}

/// `attachment; filename*=UTF-8''na%C3%AFve.txt` oder `filename="a b.zip"`
pub fn disposition_filename(cd: &str) -> Option<String> {
    let mut plain = None;
    for part in cd.split(';').map(str::trim) {
        let Some((k, v)) = part.split_once('=') else { continue };
        let k = k.trim().to_ascii_lowercase();
        let v = v.trim();
        if k == "filename*" {
            // RFC 5987: charset'lang'wert
            let enc = v.splitn(3, '\'').nth(2).unwrap_or(v);
            if let Some(n) = sanitize(&percent_decode(enc.trim_matches('"'))) {
                return Some(n);
            }
        } else if k == "filename" {
            plain = sanitize(v.trim_matches('"'));
        }
    }
    plain
}

/// Letztes Pfadsegment der URL (ohne Query), URL-dekodiert
pub fn url_filename(url: &str) -> Option<String> {
    let no_query = url.split(['?', '#']).next()?;
    let after_scheme = no_query.split_once("://").map_or(no_query, |(_, r)| r);
    let (_, path) = after_scheme.split_once('/')?;
    let last = path.trim_end_matches('/').rsplit('/').next()?;
    sanitize(&percent_decode(last))
}

pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Dateiname ohne Pfadanteile und ohne Zeichen, die Android/FAT nicht mag
pub fn sanitize(name: &str) -> Option<String> {
    let n: String = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .map(|c| if c.is_control() || r#"<>:"|?*"#.contains(c) { '_' } else { c })
        .collect();
    let n = n.trim().trim_start_matches('.').to_string();
    (!n.is_empty()).then_some(n)
}

/// Freier Speicher im Ordner (oder seinem naechsten existierenden Elternordner)
pub fn free_space(dir: &std::path::Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let mut d = dir;
    while !d.exists() {
        d = d.parent()?;
    }
    let c = CString::new(d.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

/// "datei.iso" -> "datei (1).iso", "datei (2).iso", ... bis ein freier Name gefunden ist
pub fn free_name(dir: &std::path::Path, name: &str) -> String {
    free_name_except(dir, name, |_| false)
}

/// Wie `free_name`, meidet zusaetzlich Pfade, fuer die `busy` true liefert (laufende Downloads)
pub fn free_name_except(dir: &std::path::Path, name: &str, busy: impl Fn(&std::path::Path) -> bool) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..10_000)
        .map(|i| format!("{stem} ({i}){ext}"))
        .find(|n| {
            let p = dir.join(n);
            !p.exists() && !dir.join(format!("{n}.aria2")).exists() && !busy(&p)
        })
        .unwrap_or_else(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names() {
        assert_eq!(disposition_filename("attachment; filename=\"a b.zip\"").as_deref(), Some("a b.zip"));
        assert_eq!(disposition_filename("attachment; filename=x.bin; filename*=UTF-8''na%C3%AFve%20f.txt").as_deref(), Some("naïve f.txt"));
        assert_eq!(disposition_filename("inline; filename=\"../../etc/passwd\"").as_deref(), Some("passwd"));
        assert_eq!(url_filename("https://h.de/dl/Mein%20Film.mkv?token=1").as_deref(), Some("Mein Film.mkv"));
        assert_eq!(url_filename("https://h.de/"), None);
        assert_eq!(url_filename("https://h.de/a+b%zz%ä.zip").as_deref(), Some("a+b%zz%ä.zip"));
        let d = std::env::temp_dir().join("ferrodl-free-name-test");
        let _ = std::fs::create_dir_all(&d);
        std::fs::write(d.join("f.iso"), b"").unwrap();
        assert_eq!(free_name(&d, "f.iso"), "f (1).iso");
        assert!(free_space(&d).unwrap_or(0) > 0);
    }
}
