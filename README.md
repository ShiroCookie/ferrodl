# FerroDL – Download-Manager für Android (Rust + aria2c)

[![Android APK](https://github.com/ShiroCookie/ferrodl/actions/workflows/android.yml/badge.svg)](https://github.com/ShiroCookie/ferrodl/actions/workflows/android.yml)

Einfacher Download-Manager im Stil von *Download Navi*: komplett in Rust (UI mit
[Slint](https://slint.dev)), als Download-Engine läuft **aria2c** im Hintergrund und wird
per JSON-RPC gesteuert.

## Funktionen

### Videos (YouTube & Co.) mit SponsorBlock

- Link teilen oder einfügen (youtube.com `watch`/`shorts`/`live`, youtu.be, music/m.youtube.com,
  SoundCloud, Bandcamp, media.ccc.de, PeerTube/Framatube). FerroDL löst ihn mit
  [NewPipeExtractor](https://github.com/TeamNewPipe/NewPipeExtractor) auf, kein yt-dlp.
  Andere Links bleiben normale Downloads.
- **Qualität** (Standard in den Einstellungen, im Hinzufügen-Dialog pro Download änderbar): Beste / 2160p / 1440p / 1080p / 720p / 480p / Audio (Original) / Audio MP3.
  Getrennte Bild- und Tonspuren werden beide geladen, eine Karte zeigt den gemeinsamen Fortschritt.
  YouTube lädt FerroDLs eigener Abschnitts-Downloader (`src/chunked.rs`): bis zu 8 Verbindungen holen
  nacheinander 10-MB-Abschnitte (gemessen ~100 MB/s statt ~3 MB/s mit einer langen Anfrage). Er lädt nur
  per https von YouTube-Videoservern (auch bei Umleitungen), prüft jede Antwort auf den angefragten Bereich
  und führt nichts aus. Fortsetzen nach Abbruch, Pause, Nur-WLAN, Tempolimit und automatische Wiederholung
  gelten auch hier. Mit Multilink nutzt er auch Mobilfunk; lehnt YouTube das andere Netz ab (die Links sind
  an die IP gebunden), lädt er direkt weiter. Abgelaufene Links werden automatisch erneuert.
- **SponsorBlock:** Segmente werden über die
  [SponsorBlock-API](https://sponsor.ajay.app) abgefragt (nur ein Hash-Präfix der Video-ID verlässt das Gerät)
  und mit ffmpeg **ohne Neukodierung** (`-c copy`) aus der Datei geschnitten. Pro Kategorie einstellbar:
  *Schneiden*, *Markieren* (wird als Kapitel eingetragen) oder *Ignorieren*.
  Standard: Sponsor, Eigenwerbung und Interaktionshinweise schneiden; Intro, Outro und Vorschau markieren.
  Überlappende Segmente werden zusammengefasst. Ist die API nicht erreichbar, wird das Video unverändert gespeichert.
  Weil ohne Neukodierung nur an Keyframes geschnitten werden kann, bleibt manchmal ein Rest von wenigen Sekunden.
- **Container** MKV (Standard, verträgt jeden Codec) oder MP4.
- **Streamen ohne Download:** „Abspielen“ im Hinzufügen-Dialog oder „Mit FerroDL abspielen“ im Teilen-Menü
  startet das Video sofort im eingebauten Player. Die zu schneidenden
  SponsorBlock-Stellen fehlen dabei sekundengenau (*Markieren* gibt es nur beim Herunterladen). FerroDL reicht
  die Daten über einen kleinen Server weiter, der nur auf dem Gerät und nur mit zufälliger Adresse erreichbar
  ist (`src/stream.rs`), und erneuert abgelaufene Links während der Wiedergabe.
- **Eingebauter Player** (libmpv): Tempo von 0,5× bis 3× (wird gemerkt; Finger auf dem Bild halten = 2×),
  Doppeltippen links/rechts springt 10 Sekunden, waagerecht wischen spult, senkrecht wischen ändert links
  die Helligkeit und rechts die Lautstärke. Beim Wechsel in eine andere App läuft das Video als
  Mini-Player (Bild-im-Bild) weiter. Restzeit und Uhrzeit des Endes richten sich nach dem Tempo, die
  Zeitleiste zeigt auch, wie weit schon vorgeladen ist. Darunter stehen beim Streamen Vorsprung, Datenmenge,
  Füllstand und Ladetempo; wie viel höchstens vorgeladen wird (MB und Laufzeit), steht in den Einstellungen. Wer lieber eine andere App nimmt, schaltet in den Einstellungen
  „Videos in anderer App abspielen“ ein; Streams gehen dann an
  [mpv](https://github.com/mpv-android/mpv-android).
- **Weiterschauen:** Die Position wird alle 5 Sekunden gesichert (andere Apps melden sie erst beim
  Schließen); Streams und fertige Dateien starten beim nächsten Mal dort. Die letzten 50 gestreamten
  Videos stehen in der Liste.
- Abgelaufene Stream-Links werden automatisch neu aufgelöst. Fehler stehen direkt auf der Karte.

### Tab „Videos“ (nach dem Vorbild von [Hyperbolic](https://github.com/ShiroCookie/hyperbolic))

- **Start:** „Weiterschauen“ (Streams und Dateien mit gemerkter Position), „Später ansehen“ und das Neueste
  aus den Abos. Jede Kachel: Abspielen (Geladenes von der Platte, sonst als Stream), Laden, Später, Gesehen.
- **Abos:** alle Videos der abonnierten Kanäle mit Suche, Kanalfilter und „Nur ungesehene“. Die Zahl am Tab
  zeigt neue Videos. Zu Ende Geschautes gilt automatisch als gesehen.
- **Kanäle:** nach Namen suchen oder per Link oder `@name` abonnieren, einen Kanal aus der YouTube-App teilen oder eine Liste
  importieren (CSV-Export aus Hyperbolic oder Google Takeout).
- Kein YouTube-Konto nötig: Neue Videos kommen aus dem öffentlichen RSS-Feed je Kanal (je 15 Videos, ohne
  Shorts und Livestreams), beim Öffnen und alle 30 Minuten, solange die App offen ist. Antwortet
  der Feed nicht, liest FerroDL die Videos von der Kanalseite (Zeiten dann nur ungefähr). Die
  Videodauer kommt ebenfalls von der Kanalseite, geladen nur, wenn ein Kanal neue Videos hat. Abos und Merkliste
  liegen nur auf dem Gerät (`subs.json`), Vorschaubilder kommen von `i.ytimg.com`.

### Statistik und Sync

- **Statistik:** gesparte Zeit durch SponsorBlock, geladene und gestreamte Videos, Datenmenge, Aufteilung nach
  Seite und Kategorie, zuletzt geschnittene Videos.
- **Sync mit [Hyperbolic](https://github.com/ShiroCookie/hyperbolic)** über den eigenen Sync-Server (dort
  `sync-server/`): Abos, „Später ansehen“, Gesehenes, die Stelle im Video und die Statistik. Einrichten unter
  Einstellungen → „Sync mit Hyperbolic“ per QR-Code (Hyperbolic oder Webseite des Servers), mit dem Kopplungslink
  (`https://server/#key=…`) oder mit Adresse und Zugangsschlüssel. Die Kamera-Berechtigung wird erst beim
  Scannen abgefragt; Bilder bleiben auf dem Gerät.
- Abgeglichen wird beim Öffnen, kurz nach jeder Änderung und alle drei Minuten, solange die App offen ist.
  Ohne Netz werden Änderungen gemerkt und nachgereicht. Fehlende oder defekte Dateien gelten nie als Löschung. Beim ersten Verbinden wird nichts überschrieben.
- Außerhalb des eigenen Netzes oder VPNs nur mit `https://` benutzen: Bei `http://` geht der Schlüssel
  unverschlüsselt durchs Netz.

### Allgemein

- **Tablet und Querformat:** Leiste links statt unten, Kacheln und Karten in mehreren Spalten.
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
- **Öffnen:** Fertige Downloads und Videos haben einen „Öffnen“-Knopf. Videos öffnet der eingebaute Player,
  bei allem anderen fragt Android nach der App. Dafür gibt FerroDL genau diese Datei lesend frei (eigener, nicht exportierter
  Datei-Anbieter, nur vom Nutzer gewählte Dateien, nie interne App-Daten).
  „Ordner“ zeigt den Speicherort im Dateimanager (Ordner-Link des Android-Speichers, sonst
  `resource/folder`; nur im gemeinsamen Speicher, nicht in `Android/data`).
- **Hintergrund:** Solange etwas lädt, hält FerroDL Prozessor und WLAN auch bei ausgeschaltetem Display
  wach (WakeLock/WifiLock). Beim Warten auf Netz oder WLAN, bei Pause und am Ende nicht.
- **Benachrichtigung** bei „fertig“ und „fehlgeschlagen“ (nur wenn FerroDL nicht gerade zu sehen ist und
  kein automatischer neuer Versuch ansteht). Antippen öffnet die fertige Datei.
- **Verlauf:** Fertige Downloads bleiben über Neustarts in der Liste (`history.json`, höchstens 500,
  neueste oben, zusammen mit fertigen Videos). „Datei nicht mehr vorhanden“, wenn sie gelöscht wurde.
- **Auswählen:** Karten markieren (einzeln, „Alle“ oder „Fertige“) und gemeinsam entfernen, auf Wunsch
  mit Dateien. Laufende Downloads werden dabei abgebrochen.
- Liste mit Fortschritt, Geschwindigkeit, Restzeit, aktiven Verbindungen; Pause/Fortsetzen,
  Wiederholen, Entfernen (optional mit Datei), alle pausieren/fortsetzen.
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
| `src/chunked.rs` | Abschnitts-Downloader für YouTube (Sicherheitsregeln oben in der Datei) |
| `src/stream.rs` | Lokaler Server fürs Streaming an den Player |
| `PlayerActivity.java` | Eingebauter Player (libmpv) mit Mini-Player |
| `src/video.rs` | Video-Erkennung, SponsorBlock, ffmpeg-Schnitt |
| `src/manager/jobs.rs` | Video-Jobs: Auflösen, Teil-Downloads, Nachbearbeitung |
| `src/files.rs` | Dateien im App-Ordner sicher lesen und schreiben (Defektes wird als `.defekt` aufgehoben) |
| `src/subs.rs`, `src/manager/videos.rs` | Abos und Tab „Videos“ |
| `src/sync.rs`, `src/manager/sync.rs` | Einträge für Sync und Statistik, Abgleich mit dem Server |
| `src/manager/stats.rs` | Zahlen der Statistikseite |
| `src/lib.rs` | UI-Anbindung, Einstellungen, `android_main` |
| `src/android_share.rs` | JNI-Brücke zum Teilen |
| `app/src/main/java/…/VideoExtractor.java` | NewPipeExtractor-Anbindung (per JNI aufgerufen) |
| `app/src/main/java/…/MainActivity.java` | dünne Hülle um `NativeActivity`: empfängt geteilte Links, öffnet das Teilen-Menü |
| `ui/app.slint` | Oberfläche |

aria2c und ffmpeg werden als `lib/arm64-v8a/libaria2c.so` bzw. `libffmpeg.so` ins APK gepackt. Android führt ab Version 10 nur
Dateien aus dem nativeLibraryDir aus, deshalb ist `extractNativeLibs=true` gesetzt.

## APK bauen

### Einfach: GitHub Actions
Der Workflow `.github/workflows/android.yml` baut bei jedem Push die APK (Artefakt *FerroDL-apk*).
**Releases entstehen automatisch:** Steht auf `main` eine Version in `Cargo.toml`, für die es noch
kein Release gibt, wird nach erfolgreichem Build ein Release mit dieser Version als Tag (z. B. `0.3.2`)
und der signierten APK veröffentlicht. Für ein neues Release also nur die Version anheben.
Ein im Web angelegtes Release bzw. ein Tag `v…` bekommt die signierte APK ebenfalls angehängt.
Für gleichbleibende Signatur (Updates per Obtainium ohne Neuinstallation) müssen die Secrets
`KEYSTORE_B64` (base64 des Keystores) und `KEYSTORE_PASSWORD` gesetzt sein; ohne sie bricht ein Release-Build ab.

`.github/workflows/update-newpipe.yml` prüft täglich, ob es eine neue NewPipeExtractor-Version gibt.
Wenn ja, hebt er sie und die Patch-Version an, baut und signiert und veröffentlicht ein Release.
Schlägt der Build fehl, gibt es kein Release, und der Lauf wird rot angezeigt.

`.github/workflows/update-deps.yml` hebt monatlich die übrigen Abhängigkeiten an (`scripts/update-deps.sh`:
Rust-Pakete, ZXing, libmpv, FFmpeg), testet und baut sie auf dem Zweig `abhaengigkeiten` und meldet das Ergebnis
als Issue. Veröffentlicht wird erst, wenn der Zweig nach `main` übernommen wird. Neue Bauwerkzeuge werden nur gemeldet.

### Lokal (Gradle + cargo-ndk)
Voraussetzungen: Android SDK (platform 37.0, NDK 30.0.16248370), Java 17, Rust.
```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk
echo "sdk.dir=$HOME/Android/Sdk" > local.properties
./scripts/fetch-aria2.sh                        # aria2c 1.37.0 (offizielles Android-Build)
ANDROID_NDK_ROOT=$HOME/Android/Sdk/ndk/30.0.16248370 WITH_LAME=1 ./scripts/build-ffmpeg.sh
./gradlew installDebug                          # aufs per USB verbundene Handy
./gradlew assembleRelease                       # app/build/outputs/apk/release/
```
Signieren: `keystore.properties` (nicht einchecken!) mit `storeFile`, `storePassword`, `keyAlias`,
`keyPassword`, oder die Umgebungsvariablen `FERRODL_KEYSTORE`, `FERRODL_KEYSTORE_PASSWORD`,
`FERRODL_KEY_ALIAS`, `FERRODL_KEY_PASSWORD`. Ohne Angaben wird mit dem Debug-Schlüssel signiert.

### Desktop (zum Entwickeln)
Mit installiertem `aria2c` einfach `cargo run`. Multilink lässt sich am PC mit mehreren
Quelladressen testen: `FERRODL_BIND_ADDRS=192.168.1.10,10.0.0.5 cargo run`.
Headless-Test der Logik: `cargo run --example headless -- <url> ...`
Videos am PC: `FERRODL_JAVA_CP=<Klassenpfad mit NewPipeExtractor>` (ruft `VideoExtractor` per `java` auf),
`FERRODL_FFMPEG=<pfad>` (sonst `ffmpeg` aus dem PATH).

## Grenzen

- Wird der App-Prozess trotz Hintergrund-Dienst beendet, werden die Downloads beim nächsten Start
  aus der Session fortgesetzt (getestet: harter Abbruch mitten im Download → wird fortgesetzt).
- Multilink verteilt Verbindungen reihum auf alle nicht gemiedenen Netze.
  Mobilfunk-Traffic kostet Datenvolumen.
- Nur arm64 (praktisch alle aktuellen Geräte).

## Lizenz

GPLv3 oder neuer, siehe [LICENSE](LICENSE). FerroDL nutzt NewPipeExtractor (GPLv3),
[libmpv-android](https://github.com/jarnedemeulemeester/libmpv-android) (GPLv3+),
aria2 (GPLv2+) und FFmpeg (LGPL/GPL, mit LAME).
