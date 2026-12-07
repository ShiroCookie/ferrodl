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
}

pub fn probe(url: &str, user_agent: &str) -> Probe {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Probe { ranges: RangeSupport::Unknown("kein HTTP-Link".into()), size: None };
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
        Err(e) => return Probe { ranges: RangeSupport::Unknown(e.to_string()), size: None },
    };
    let status = resp.status().as_u16();
    let header = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_owned);

    match status {
        206 => {
            // Content-Range: bytes 0-0/123456   (Gesamtgroesse kann auch "*" sein)
            let size = header("content-range")
                .and_then(|cr| cr.rsplit('/').next().map(str::to_owned))
                .and_then(|s| s.trim().parse().ok());
            Probe { ranges: RangeSupport::Yes, size }
        }
        200 => {
            let size = header("content-length").and_then(|s| s.trim().parse().ok());
            Probe { ranges: RangeSupport::No, size }
        }
        // Manche Server lehnen bytes=0-0 bei 0-Byte-Dateien ab
        416 => Probe { ranges: RangeSupport::No, size: Some(0) },
        s => Probe { ranges: RangeSupport::Unknown(format!("HTTP {s}")), size: None },
    }
    // Antwort wird hier verworfen, der Body (bei 200 evtl. riesig) wird nicht gelesen.
}
