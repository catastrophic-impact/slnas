#!/usr/bin/env bash
# Run inside slnas-box. Downloads a pinned static ffmpeg (GPLv3 build by John Van Sickle) and unpacks only
# the ffmpeg program plus its license text into .build/ffmpeg. Verified against a pinned checksum.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CACHE="$HOME/tools/ffmpeg"
URL=https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-amd64-static.tar.xz
SHA=abda8d77ce8309141f83ab8edf0596834087c52467f6badf376a6a2a4c87cf67   # ffmpeg 7.0.2 static
mkdir -p "$CACHE" "$ROOT/.build"
if ! { [ -f "$CACHE/ff.tar.xz" ] && echo "$SHA  $CACHE/ff.tar.xz" | sha256sum -c --quiet -; }; then
  curl -fsSL -o "$CACHE/ff.tar.xz.part" "$URL"
  echo "$SHA  $CACHE/ff.tar.xz.part" | sha256sum -c --quiet - || { rm -f "$CACHE/ff.tar.xz.part"; echo "ffmpeg checksum mismatch (the site may have published a newer release; update URL/SHA deliberately)" >&2; exit 1; }
  mv "$CACHE/ff.tar.xz.part" "$CACHE/ff.tar.xz"
fi
OUT="$ROOT/.build/ffmpeg"
rm -rf "$OUT"; mkdir -p "$OUT"
tar xJf "$CACHE/ff.tar.xz" -C "$OUT" --strip-components=1 --wildcards '*/ffmpeg' '*/GPLv3.txt' '*/readme.txt'
chmod +x "$OUT/ffmpeg"
cat > "$OUT/SLNAS-NOTICE.txt" <<'N'
This folder holds an unmodified static build of FFmpeg 7.0.2 (https://ffmpeg.org), licensed GPLv3 (see GPLv3.txt).
Build by John Van Sickle: https://johnvansickle.com/ffmpeg/ - source and build details are published there (see readme.txt).
SLNAS runs it as a separate program to convert videos while streaming.
N
