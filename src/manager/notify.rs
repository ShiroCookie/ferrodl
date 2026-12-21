//! Benachrichtigung, wenn ein Download fertig oder endgueltig fehlgeschlagen ist.
//! Verglichen werden die Karten: gemeldet wird, was seit dem letzten Abruf neu dazukam.
use super::{history, Manager, Row};
use std::collections::HashSet;

/// Karte in einem Zustand, der gemeldet wird?
fn reportable(r: &Row) -> bool {
    // fertige aria2-Downloads erst, wenn sie im Verlauf stehen (nicht: Magnet-Metadaten)
    r.failed || (r.state == "complete" && (history::is_history(&r.id) || r.id.starts_with('v')))
}

/// Neue Meldungen; `seen` ist danach der aktuelle Stand. Beim ersten Abgleich (App-Start)
/// wird nichts gemeldet, das sind alte Eintraege.
fn fresh<'a>(seen: &mut Option<HashSet<String>>, rows: &'a [Row]) -> Vec<&'a Row> {
    let now: Vec<&Row> = rows.iter().filter(|r| reportable(r)).collect();
    // Zustand gehoert zum Schluessel: Fehler -> Wiederholen -> fertig sind zwei Meldungen
    let key = |r: &Row| format!("{}:{}", r.failed, r.id);
    let new = match seen {
        Some(old) => now.iter().copied().filter(|r| !old.contains(&key(r))).collect(),
        None => Vec::new(),
    };
    *seen = Some(now.into_iter().map(key).collect());
    new
}

impl Manager {
    pub(super) fn notify_changes(&mut self, rows: &[Row]) {
        for r in fresh(&mut self.notified, rows) {
            let title = if r.failed { "Download fehlgeschlagen" } else { "Download fertig" };
            let text = if r.failed && !r.error.is_empty() { format!("{}\n{}", r.name, r.error) } else { r.name.clone() };
            #[cfg(target_os = "android")]
            crate::android_share::notify(&r.id, title, &text, &r.path, r.failed);
            #[cfg(not(target_os = "android"))]
            crate::log_msg(&format!("{title}: {text}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, state: &str, failed: bool) -> Row {
        Row { id: id.into(), state: state.into(), failed, ..Default::default() }
    }

    #[test]
    fn reports_each_change_once() {
        let mut seen = None;
        let ids = |v: Vec<&Row>| v.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        // Altbestand beim Start: still
        assert!(fresh(&mut seen, &[row("h1", "complete", false)]).is_empty());
        let rows = [row("h1", "complete", false), row("v2", "active", false), row("a3", "error", false)];
        assert!(fresh(&mut seen, &rows).is_empty(), "laufend bzw. neuer Versuch geplant");
        let rows = [row("h1", "complete", false), row("v2", "error", true), row("a4", "complete", false)];
        assert_eq!(ids(fresh(&mut seen, &rows)), ["v2"]);
        assert!(fresh(&mut seen, &rows).is_empty());
        // wiederholt und fertig
        assert!(fresh(&mut seen, &[row("v2", "active", false)]).is_empty());
        assert_eq!(ids(fresh(&mut seen, &[row("v2", "complete", false)])), ["v2"]);
    }
}
