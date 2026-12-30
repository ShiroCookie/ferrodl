#!/usr/bin/env bash
# Baut ein minimales ffmpeg fuer Android arm64 und legt es als
# android-libs/arm64-v8a/libffmpeg.so ab (Android fuehrt ab Version 10 nur Dateien
# aus dem nativeLibraryDir aus, daher der .so-Name; es ist ein normales Programm).
#
# Enthalten: Ein-/Auslesen von mp4/m4a/webm/mkv/ogg/mp3, concat (Schneiden ohne
# Neu-Kodieren), Kapitel; der VP9-Decoder ist noetig, damit VP9 in MP4 einen gueltigen Kopf
# bekommt (Farbformat); mit WITH_LAME=1 zusaetzlich MP3-Kodierung (libmp3lame).
#
# Braucht: ANDROID_NDK_ROOT (oder ANDROID_NDK_HOME), make, curl, nasm nicht noetig.
set -euo pipefail
FFMPEG_VER="${FFMPEG_VERSION:-7.1.6}"
LAME_VER="3.100"
API=26
NDK="${ANDROID_NDK_ROOT:-${ANDROID_NDK_HOME:?ANDROID_NDK_ROOT fehlt}}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${WORK:-$ROOT/build/ffmpeg}"
OUT="$ROOT/android-libs/arm64-v8a/libffmpeg.so"
TC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
CC="$TC/aarch64-linux-android${API}-clang"
PREFIX="$WORK/prefix"
JOBS="$(nproc)"
mkdir -p "$WORK" "$PREFIX" "$(dirname "$OUT")"
cd "$WORK"

EXTRA_FLAGS=()
if [ "${WITH_LAME:-0}" = 1 ]; then
  if [ ! -f "$PREFIX/lib/libmp3lame.a" ]; then
    echo "== lame $LAME_VER"
    curl -fsSL -o lame.tar.gz "https://downloads.sourceforge.net/project/lame/lame/${LAME_VER}/lame-${LAME_VER}.tar.gz"
    rm -rf "lame-$LAME_VER" && tar xf lame.tar.gz
    (cd "lame-$LAME_VER" &&
      CC="$CC" AR="$TC/llvm-ar" RANLIB="$TC/llvm-ranlib" CFLAGS="-O2 -fPIC" \
      ./configure --host=aarch64-linux-android --prefix="$PREFIX" \
        --disable-shared --enable-static --disable-frontend --disable-decoder >/dev/null &&
      make -j"$JOBS" >/dev/null && make install >/dev/null)
  fi
  EXTRA_FLAGS+=(--enable-libmp3lame --enable-encoder=libmp3lame
    --extra-cflags="-I$PREFIX/include" --extra-ldflags="-L$PREFIX/lib")
fi

echo "== ffmpeg $FFMPEG_VER"
if [ ! -d "ffmpeg-$FFMPEG_VER" ]; then
  curl -fsSL -o ffmpeg.tar.xz "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VER}.tar.xz"
  tar xf ffmpeg.tar.xz
fi
cd "ffmpeg-$FFMPEG_VER"
./configure \
  --target-os=android --arch=aarch64 --cpu=armv8-a --enable-cross-compile \
  --cc="$CC" --cxx="$CC++" --nm="$TC/llvm-nm" --ar="$TC/llvm-ar" \
  --ranlib="$TC/llvm-ranlib" --strip="$TC/llvm-strip" \
  --prefix="$PREFIX" --pkg-config=false \
  --enable-static --disable-shared --enable-pic --disable-debug --disable-doc \
  --disable-autodetect --disable-network --disable-everything \
  --disable-ffplay --disable-ffprobe --enable-ffmpeg \
  --enable-protocol=file,pipe \
  --enable-demuxer=mov,matroska,concat,ogg,mp3,aac,flac,wav,ffmetadata \
  --enable-muxer=matroska,mp4,ipod,mov,webm,ogg,opus,mp3,flac,ffmetadata \
  --enable-parser=h264,hevc,vp8,vp9,av1,opus,aac,mpegaudio,vorbis,flac \
  --enable-bsfs \
  --enable-decoder=vp9,opus,aac,vorbis,mp3,flac \
  --enable-filter=aresample,aformat,anull,null,copy,acopy \
  --extra-ldflags="-Wl,-z,max-page-size=16384" \
  "${EXTRA_FLAGS[@]}" >/dev/null
make -j"$JOBS" >/dev/null
"$TC/llvm-strip" -o "$OUT" ffmpeg
echo "OK: android-libs/arm64-v8a/libffmpeg.so ($(du -h "$OUT" | cut -f1))"
