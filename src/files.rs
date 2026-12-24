//! JSON-Dateien im App-Ordner lesen und schreiben, ohne bei einem Defekt still Daten zu verlieren.
use serde::{de::DeserializeOwned, Serialize};
use std::io::{ErrorKind, Write};
use std::path::Path;

/// `Ok(None)`: gibt es nicht. `Err`: unlesbar; die Datei liegt dann als "<Name>.defekt" daneben
/// und wird nicht ueberschrieben. Der Text ist fuer den Nutzer gedacht.
pub fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    let why = match std::fs::read(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => e.to_string(),
        Ok(d) => match serde_json::from_slice(&d) {
            Ok(v) => return Ok(Some(v)),
            // nur die Stelle: der Text koennte den Zugangsschluessel zitieren
            Err(e) => format!("Zeile {}, Zeichen {}", e.line(), e.column()),
        },
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let _ = std::fs::rename(path, path.with_file_name(format!("{name}.defekt")));
    crate::log_msg(&format!("{name} ist unlesbar: {why}"));
    Err(format!("{name} war beschädigt und wurde als {name}.defekt aufgehoben."))
}

/// Erst vollstaendig daneben schreiben, dann ersetzen: bei Absturz oder leerem Akku bleibt der alte Stand
pub fn write<T: Serialize>(path: &Path, value: &T) {
    let tmp = path.with_extension("json.tmp");
    let result = serde_json::to_vec(value).map_err(std::io::Error::from).and_then(|d| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&d)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    });
    if let Err(e) = result {
        crate::log_msg(&format!("{} nicht gespeichert: {e}", path.display()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_files_are_kept() {
        let dir = std::env::temp_dir().join(format!("ferrodl-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.json");
        assert_eq!(read::<Vec<u8>>(&p), Ok(None));
        write(&p, &vec![1u8, 2]);
        assert_eq!(read::<Vec<u8>>(&p), Ok(Some(vec![1, 2])));
        std::fs::write(&p, "[1,").unwrap();
        assert!(read::<Vec<u8>>(&p).is_err());
        assert_eq!(std::fs::read_to_string(dir.join("a.json.defekt")).unwrap(), "[1,");
        assert_eq!(read::<Vec<u8>>(&p), Ok(None));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
