//! Verlauf fertiger Downloads. aria2 vergisst fertige Downloads beim Beenden (die Session
//! enthaelt nur unfertige); deshalb wird jeder fertige Download hier eingetragen und aus
//! aria2 entfernt. Die Karten kommen danach aus dem Verlauf (auch nach einem Neustart).
use super::{Manager, Row, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};

/// So viele Eintraege werden hoechstens behalten (aelteste fallen weg)
const MAX_ITEMS: usize = 500;

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub(super) struct HistItem {
    /// "h" + aria2-gid
    pub id: String,
    pub name: String,
    pub url: String,
    pub info: String,
    /// Datei zum Oeffnen (leer bei Torrents)
    pub path: String,
    pub sizes: String,
    pub links: String,
    pub mobile_share: f32,
    /// alle Dateien (zum Loeschen)
    pub files: Vec<String>,
    /// fertig seit (Unix-Sekunden)
    pub at: u64,
}

pub(super) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub(super) fn is_history(id: &str) -> bool {
    id.starts_with('h')
}

impl Manager {
    fn history_path(&self) -> PathBuf {
        self.settings.data_dir.join("history.json")
    }

    pub(super) fn load_history(&mut self) {
        let path = self.history_path();
        self.history = self.load_file(&path).unwrap_or_default();
    }

    fn save_history(&self) {
        crate::files::write(&self.history_path(), &self.history);
    }

    /// Fertigen aria2-Download in den Verlauf uebernehmen und aus aria2 entfernen.
    /// `false`, wenn er (noch) nicht uebernommen werden soll.
    pub(super) fn record_complete(&mut self, v: &Value) -> bool {
        // Magnet-Metadaten: es folgt der eigentliche Download
        if v["followedBy"].as_array().is_some_and(|a| !a.is_empty()) {
            return false;
        }
        let row = self.make_row(v);
        let gid = row.id.clone();
        let files: Vec<String> = v["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["path"].as_str().filter(|p| !p.is_empty()).map(str::to_owned))
            .collect();
        self.history.insert(
            0,
            HistItem {
                id: format!("h{gid}"),
                name: row.name,
                url: row.url,
                info: row.info,
                path: row.path,
                sizes: row.sizes,
                links: row.links,
                mobile_share: row.mobile_share,
                files,
                at: now_secs(),
            },
        );
        self.history.truncate(MAX_ITEMS);
        self.save_history();
        let _ = self.aria.call("aria2.removeDownloadResult", vec![json!(gid)]);
        self.drop_gid(&gid);
        true
    }

    /// Karten aus dem Verlauf mit Zeitpunkt (zum Sortieren mit fertigen Videos)
    pub(super) fn history_rows(&self) -> Vec<(u64, Row)> {
        self.history
            .iter()
            .map(|h| {
                let gone = !h.path.is_empty() && !Path::new(&h.path).exists();
                let row = Row {
                    id: h.id.clone(),
                    name: h.name.clone(),
                    url: h.url.clone(),
                    links: h.links.clone(),
                    mobile_share: h.mobile_share,
                    state: "complete".into(),
                    state_text: "Fertig".into(),
                    progress: 1.0,
                    sizes: h.sizes.clone(),
                    info: if gone { format!("{} · Datei nicht mehr vorhanden", h.info) } else { h.info.clone() },
                    path: if gone { String::new() } else { h.path.clone() },
                    ..Default::default()
                };
                (h.at, row)
            })
            .collect()
    }

    /// Eintrag entfernen, auf Wunsch mit Dateien
    /// Eintraege aus dem Verlauf nehmen; zurueck kommen die IDs, die nicht darin stehen
    pub(super) fn history_remove(&mut self, ids: Vec<String>, delete: bool) -> Vec<String> {
        let (ours, others): (Vec<_>, Vec<_>) = ids.into_iter().partition(|id| self.history.iter().any(|h| h.id == *id));
        if !ours.is_empty() {
            self.history.retain(|h| {
                let gone = ours.contains(&h.id);
                if gone && delete {
                    for f in &h.files {
                        let _ = std::fs::remove_file(f);
                    }
                }
                !gone
            });
            self.save_history();
        }
        others
    }

    pub(super) fn history_clear(&mut self) {
        if !self.history.is_empty() {
            self.history.clear();
            self.save_history();
        }
    }
}
