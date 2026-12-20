#!/usr/bin/env bash
# Run inside slnas-box. Output: dist/SLNAS-<version>-x86_64.AppImage
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
. "$HOME/.cargo/env"
VER="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/app/Cargo.toml" | head -1)"
TOOLS="$HOME/tools"
mkdir -p "$TOOLS" "$ROOT/dist"
# Pinned appimagetool release; checksum is GitHub's published digest for 1.9.1.
AIT_URL=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
AIT_SHA=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
if ! { [ -f "$TOOLS/appimagetool" ] && echo "$AIT_SHA  $TOOLS/appimagetool" | sha256sum -c --quiet -; }; then
  wget -q -O "$TOOLS/appimagetool.part" "$AIT_URL"
  echo "$AIT_SHA  $TOOLS/appimagetool.part" | sha256sum -c --quiet - || { rm -f "$TOOLS/appimagetool.part"; echo "checksum mismatch" >&2; exit 1; }
  mv "$TOOLS/appimagetool.part" "$TOOLS/appimagetool"; chmod +x "$TOOLS/appimagetool"
fi
"$ROOT/packaging/fetch-emulatorjs.sh"
"$ROOT/packaging/fetch-ffmpeg.sh"
(cd "$ROOT/app" && cargo build --release)
AD="$ROOT/.build/SLNAS.AppDir"
rm -rf "$AD"; mkdir -p "$AD/usr/bin"
cp "$ROOT/app/target/release/slnas" "$AD/usr/bin/slnas"
mkdir -p "$AD/usr/share/slnas"
cp -r "$ROOT/.build/emulatorjs" "$AD/usr/share/slnas/emulatorjs"
cp -r "$ROOT/.build/ffmpeg" "$AD/usr/share/slnas/ffmpeg"
cp "$ROOT/packaging/slnas.desktop" "$ROOT/packaging/slnas.png" "$AD/"
printf '#!/bin/sh\nexec "$(dirname "$(readlink -f "$0")")/usr/bin/slnas" "$@"\n' > "$AD/AppRun"
chmod +x "$AD/AppRun"
ARCH=x86_64 "$TOOLS/appimagetool" --appimage-extract-and-run "$AD" "$ROOT/dist/SLNAS-$VER-x86_64.AppImage"
