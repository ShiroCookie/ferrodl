#!/usr/bin/env bash
# Hebt Abhaengigkeiten auf die neueste stabile Version an: Rust-Pakete (Cargo.lock), ZXing,
# libmpv und FFmpeg (nur Korrekturen derselben Linie, z. B. 7.1.x). Neue FFmpeg-Linien und
# Bauwerkzeuge (Android-Plugin, Gradle, NDK, Android-Plattform, GitHub-Bausteine) werden nur
# gemeldet. NewPipeExtractor: update-newpipe.yml.
#
# Ausgabe: Bericht (Markdown). Bricht ab, wenn eine Quelle nicht lesbar ist.
set -euo pipefail
cd "$(dirname "$0")/.."

stable() { grep -E '^[0-9]+(\.[0-9]+)+$' | sort -V; }
get() { curl -fsSL --retry 4 --retry-all-errors "$1"; }
maven() { get "$1/maven-metadata.xml" | sed -n 's/.*<version>\([^<]*\)<.*/\1/p' | stable | tail -1; }
newer() { [ "$1" != "$2" ] && [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -1)" = "$2" ]; }
# Name, Datei, Text vor der Version, neueste Version
bump() {
  local cur; cur=$(grep -oE "$3[0-9]+(\.[0-9]+)+" "$2" | head -1 | grep -oE '[0-9]+(\.[0-9]+)+$')
  [ -n "$cur" ] && [ -n "$4" ] || { echo "$1: Version nicht lesbar" >&2; exit 1; }
  newer "$cur" "$4" || return 0
  sed -i -E "s/($3)${cur//./\\.}/\1$4/" "$2"
  RAISED+="- $1: $cur → $4"$'\n'
}
# Name, bisherige Version, neueste Version
tell() {
  [ -n "$2" ] && [ -n "$3" ] || { echo "$1: Version nicht lesbar" >&2; exit 1; }
  if newer "$2" "$3"; then NEWS+="- $1: $2 → $3"$'\n'; fi
}
RAISED="" NEWS=""

CENTRAL=https://repo1.maven.org/maven2
V=$(maven $CENTRAL/com/google/zxing/core); bump ZXing app/build.gradle.kts 'zxing:core:' "$V"
V=$(maven $CENTRAL/dev/jdtech/mpv/libmpv); bump libmpv app/build.gradle.kts 'mpv:libmpv:' "$V"

FF=$(git ls-remote --tags --refs https://github.com/FFmpeg/FFmpeg | sed -n 's|.*/n||p' | stable)
CUR=$(sed -n 's/^FFMPEG_VER=.*:-\([0-9.]*\)}"$/\1/p' scripts/build-ffmpeg.sh)
LINE=$(cut -d. -f1,2 <<< "$CUR")
bump FFmpeg scripts/build-ffmpeg.sh 'FFMPEG_VERSION:-' "$(grep -E "^${LINE//./\\.}(\.|$)" <<< "$FF" | tail -1)"
tell "FFmpeg (neue Linie)" "$LINE" "$(tail -1 <<< "$FF" | cut -d. -f1,2)"

tell "Android-Plugin (AGP)" "$(sed -n 's/.*com.android.application") version "\([^"]*\)".*/\1/p' build.gradle.kts)" \
  "$(maven https://dl.google.com/android/maven2/com/android/application/com.android.application.gradle.plugin)"
tell Gradle "$(sed -n 's/.*gradle-\([0-9.]*\)-bin.*/\1/p' gradle/wrapper/gradle-wrapper.properties)" \
  "$(get https://services.gradle.org/versions/current | sed -n 's/.*"version" *: *"\([^"]*\)".*/\1/p')"

# Android-SDK: Eintraege mit <preview> und Namen wie "38.0-beta2" sind Vorabversionen
SDK=$(get https://dl.google.com/android/repository/repository2-3.xml | tr -d '\n' | sed 's/<remotePackage /\n&/g' | grep -v '<preview>')
sdk() { sed -n "s/^<remotePackage path=\"$1\([^\"]*\)\".*/\1/p" <<< "$SDK" | stable | tail -1; }
tell NDK "$(sed -n 's/.*ndkVersion = "\([^"]*\)".*/\1/p' app/build.gradle.kts)" "$(sdk 'ndk;')"
tell "Android-Plattform (compileSdk)" "$(sed -n 's/.*compileSdk = \([0-9]*\).*/\1/p' app/build.gradle.kts)" "$(sdk 'platforms;android-' | cut -d. -f1)"
for a in $(grep -hoE '[A-Za-z0-9-]+/[a-z-]+@v[0-9]+' .github/workflows/*.yml | sort -u); do
  tell "GitHub-Baustein ${a%@*}" "${a#*@v}" "$(git ls-remote --tags --refs "https://github.com/${a%@*}" \
    | sed -n 's|.*/v\([0-9]*\)$|\1|p' | sort -n | tail -1)"
done

RUST=$(cargo update 2>&1 | grep -E '^ +Updating .* -> ' | sed -E 's/^ +Updating /- /; s/ -> / → /' || true)
[ -z "$RUST" ] || RAISED+="- Rust-Pakete: $(wc -l <<< "$RUST")"$'\n'

if [ -n "$RAISED" ]; then printf '### Angehoben\n\n%s\n' "$RAISED"; fi
if [ -n "$RUST" ]; then printf '<details><summary>Rust-Pakete</summary>\n\n%s\n\n</details>\n\n' "$RUST"; fi
if [ -n "$NEWS" ]; then printf '### Nur gemeldet (größerer Sprung, von Hand)\n\n%s\n' "$NEWS"; fi
