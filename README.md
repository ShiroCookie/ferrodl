# FerroDL – Download-Manager für Android (Rust + aria2c)

[![Android APK](https://github.com/ShiroCookie/ferrodl/actions/workflows/android.yml/badge.svg)](https://github.com/ShiroCookie/ferrodl/actions/workflows/android.yml)

Einfacher Download-Manager im Stil von *Download Navi*: komplett in Rust (UI mit
[Slint](https://slint.dev)), als Download-Engine läuft **aria2c** im Hintergrund und wird
per JSON-RPC gesteuert.

## Funktionen

- **Automatische Multi-Verbindungs-Erkennung:** Vor jedem Download schickt FerroDL
  `Range: bytes=0-0` an den Server.
  - `206 Partial Content` → Download mit bis zu *N* Verbindungen (einstellbar, 1–16)
  - `200 OK` (Range ignoriert) → 1 Verbindung
  - Prüfung nicht möglich (FTP, Fehler, Timeout) → *N* Verbindungen, abgesichert durch den Fallback
- **Fallback:** Bricht ein Download mit mehreren Verbindungen mit einem Fehler ab, macht
  FerroDL **einmalig mit genau einer Verbindung** weiter, der bisherige Fortschritt bleibt erhalten.
  Bei Fehlern, die das nicht beheben würde (404, Speicher voll, Auth, Dateifehler), passiert das nicht.
  (aria2 fängt viele Probleme schon selbst ab, der Fallback greift, wenn aria2 aufgibt.)
- **Automatisch fortsetzen:** Bricht ein Download wegen Netzproblemen ab (Timeout, kein Netz,
  DNS, Server überlastet), wartet FerroDL aufs Netz und setzt ihn dann fort, ohne die Verbindungen
  zu reduzieren. Sonstige Fehler werden mit wachsender Pause (10 s … 10 min) bis zu 8-mal wiederholt.
  Die Karte zeigt „Wartet auf Netz“ bzw. „Neuer Versuch in … s“.
- **Nur WLAN** (pro Download, im Hinzufügen-Dialog): Ohne WLAN wird pausiert („Wartet auf WLAN“),
  mit WLAN geht es automatisch weiter. Solche Downloads laufen immer über das WLAN.
- **Hinzufügen-Dialog:** prüft den Link schon beim Eingeben und zeigt Größe, Range-Unterstützung und
  freien Speicher. Schlägt den Dateinamen vom Server vor (`Content-Disposition`, sonst aus der URL),
  Name und Ordner lassen sich ändern. Gibt es die Datei schon: *Umbenennen* („datei (1).iso“),
  *Überschreiben* oder *Überspringen*; eine vorhandene Teildatei wird fortgesetzt.
  Zwei gleichzeitig gestartete Downloads mit gleichem Namen bekommen getrennte Dateien.
- **Speicherplatz:** Reicht der freie Speicher nicht, warnt der Dialog („Trotzdem starten“);
  ohne Dialog (z. B. mehrere Links) startet der Download dann nicht.
- **Tempolimit** für alle Downloads zusammen (256 KB/s … 100 MB/s), in den Einstellungen.
- **Warteschlange sortieren:** Wartende/pausierte Downloads mit *Zuerst*, ↑ und ↓ verschieben.
- **Zwischenablage:** Liegt beim Öffnen der App ein neuer Link in der Zwischenablage, bietet ein Banner
  an, ihn hinzuzufügen. Jeder Clip wird nur einmal gelesen (spart den Android-Hinweis „eingefügt“).
- **Multilink (WLAN + Mobilfunk gleichzeitig)**, live umschaltbar: Downloads mit mehreren
  Verbindungen laufen über einen kleinen lokalen Tunnel-Proxy in FerroDL. Er verteilt jede neue
  Verbindung reihum auf alle Netze mit Internet und bindet den Socket dafür per
  `android_setsocknetwork` an das jeweilige Netz (DNS ebenfalls über das Netz).
  Beim Einschalten fordert die App Mobilfunk aktiv an (Android schaltet ihn sonst bei WLAN ab).
  Laufende Downloads werden beim Umschalten kurz pausiert und fortgesetzt, damit sich die
  Verbindungen sofort neu verteilen. Die Anzeige zeigt den Durchsatz pro Netz.
  Downloads mit nur einer Verbindung gehen direkt übers Standardnetz.
- **Aufteilung pro Download:** Läuft ein Download über mehrere Netze, zeigt seine Karte einen
  Zweifarben-Balken (Grundfarbe = WLAN, Orange = Mobil) und z. B.
  „WLAN 10,8 MB (77 %) · 1,7 MB/s   Mobil 3,3 MB (23 %) · 477 KB/s“. Dafür bekommt jeder
  Multi-Download eine eigene gid, die aria2 als Proxy-Benutzernamen mitschickt; so ordnet der Proxy
  jedes Byte Download und Netz zu. Gezählt wird, was über die Leitung kam (inkl. etwas Protokoll-Overhead).
  Die Werte gelten bis zum App-Neustart.
- **Langsames Netz automatisch meiden** (Einstellung, standardmäßig an): Der Proxy misst je Netz den
  Durchsatz pro Verbindung (gleitender Mittelwert über ~6 s). Schafft ein Netz weniger als 25 % des
  besten, bekommt es vorübergehend keine Verbindungen mehr, und laufende Downloads werden umverteilt.
  Nach 60 s wird es erneut getestet; fällt es wieder durch, verdoppelt sich die Pause (bis 16 min).
  Das hilft vor allem gegen das „Warten auf die letzten langsamen Stücke“ am Ende eines Downloads.
- **Teilen:** Links aus Browser & Co. per „Teilen → FerroDL“ empfangen (die App öffnet „Download
  hinzufügen“ mit dem Link, Begleittext wird herausgefiltert). Jeder Download hat einen „Teilen“-Knopf
  für seinen Link.
- **Grundfarbe** wählbar (10 Vorgaben + Farbtonregler), Standard Grün; Hell-/Dunkelmodus folgt dem System.
- Liste mit Fortschritt, Geschwindigkeit, Restzeit, aktiven Verbindungen; Pause/Fortsetzen,
  Wiederholen, Entfernen (optional mit Datei), alle pausieren/fortsetzen, Fertige leeren.
- Mehrere Links auf einmal (durch Leerzeichen getrennt), „Einfügen“-Knopf.
- Downloads überleben einen App-Neustart (aria2-Session, alle 10 s gespeichert).
- Ziel: `/storage/emulated/0/Download/FerroDL` (Android 11+ erlaubt das ohne Berechtigung),
  sonst der App-Ordner `Android/data/dev.ferrodl.app/files/Download`. Einstellbar.

## Aufbau

| Datei | Inhalt |
|---|---|
| `src/aria2.rs` | Start von aria2c, JSON-RPC-Client, CA-Bundle aus den Android-Systemzertifikaten |
| `src/probe.rs` | Range-Erkennung |
| `src/manager.rs` | Worker-Thread: Befehle, Polling, Fallback-Logik, Multilink-Umschalten |
| `src/multilink.rs` | CONNECT-Proxy, Netzwerk-Erkennung per JNI, Socket-Binding (NDK) |
| `src/lib.rs` | UI-Anbindung, Einstellungen, `android_main` |
| `src/android_share.rs` | JNI-Brücke zum Teilen |
| `java/…/MainActivity.java` | dünne Hülle um `NativeActivity`: empfängt geteilte Links, öffnet das Teilen-Menü |
| `ui/app.slint` | Oberfläche |

aria2c wird als `lib/arm64-v8a/libaria2c.so` ins APK gepackt. Android führt ab Version 10 nur
Dateien aus dem nativeLibraryDir aus, deshalb ist `extractNativeLibs=true` gesetzt.

## APK bauen

### Einfach: GitHub Actions
Projekt in ein GitHub-Repo pushen. Der Workflow `.github/workflows/android.yml` baut das APK
und hängt es als Artefakt *FerroDL-apk* an. Ein Tag `v…` (z. B. `git tag v0.2.0 && git push origin v0.2.0`)
erstellt bzw. bestückt ein GitHub-Release mit der APK. Für gleichbleibende Signatur (Updates ohne
Neuinstallation) die Secrets `KEYSTORE_B64` (base64 des Keystores) und `KEYSTORE_PASSWORD` setzen.

### Lokal
Voraussetzungen: Android SDK + NDK, Java 17, Rust.
```sh
rustup target add aarch64-linux-android
cargo install cargo-apk2
export ANDROID_HOME=$HOME/Android/Sdk
export ANDROID_NDK_ROOT=$ANDROID_HOME/ndk/<version>
./scripts/fetch-aria2.sh              # holt aria2c 1.37.0 (offizielles Android-Build)
cargo apk2 run --lib                  # Debug-Build aufs per USB verbundene Handy
# Release:
keytool -genkeypair -keystore release.keystore -alias ferrodl -keyalg RSA -keysize 2048 -validity 10000
CARGO_APK_RELEASE_KEYSTORE=$PWD/release.keystore CARGO_APK_RELEASE_KEYSTORE_PASSWORD=... \
  cargo apk2 build --release --lib
```

### Desktop (zum Entwickeln)
Mit installiertem `aria2c` einfach `cargo run`. Multilink lässt sich am PC mit mehreren
Quelladressen testen: `FERRODL_BIND_ADDRS=192.168.1.10,10.0.0.5 cargo run`.
Headless-Test der Logik: `cargo run --example headless -- <url> ...`

## Grenzen

- Wird der App-Prozess trotz Hintergrund-Dienst beendet, werden die Downloads beim nächsten Start
  aus der Session fortgesetzt (getestet: harter Abbruch mitten im Download → wird fortgesetzt).
- Multilink verteilt Verbindungen reihum auf alle nicht gemiedenen Netze.
  Mobilfunk-Traffic kostet Datenvolumen.
- Nur arm64 (praktisch alle aktuellen Geräte).
