# Hinweise für die Arbeit an FerroDL

## Abhängigkeiten aktuell halten

Bei jeder Änderung, die veröffentlicht wird, vorher prüfen, ob Abhängigkeiten veraltet sind oder
bekannte Lücken haben, und sie anheben:

- `scripts/update-deps.sh` hebt Rust-Pakete, ZXing, libmpv und FFmpeg (gleiche Linie) an und meldet
  neue Bauwerkzeuge (Android-Plugin, Gradle) und neue FFmpeg-Linien.
- Nur stabile Versionen, keine Alpha/Beta/RC.
- Große Sprünge (Bauwerkzeuge, neue Hauptversionen) getrennt von anderen Änderungen und zuerst auf
  einem Nebenzweig bauen und testen.
- NewPipeExtractor läuft täglich von selbst (`update-newpipe.yml`), der Rest monatlich als Testbau
  mit Meldung (`update-deps.yml`), ohne automatische Veröffentlichung.
