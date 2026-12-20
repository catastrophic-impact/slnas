#!/usr/bin/env bash
# Run inside slnas-box. Downloads a pinned EmulatorJS plus the chosen cores, verifies them against
# packaging/emulatorjs.sha256, applies the offline patches and assembles .build/emulatorjs/ (copied into the AppImage).
# `--make-manifest` rewrites the checksum list (only after deliberately changing VERSION or the core list).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION=4.2.3
CDN=https://cdn.emulatorjs.org/stable/data/cores
TAR_URL=https://github.com/EmulatorJS/EmulatorJS/archive/refs/tags/v$VERSION.tar.gz
# Light systems plus N64, PS1, PSP and DS. ppsspp only exists as a threaded build.
CORES="fceumm snes9x gambatte mgba smsplus genesis_plus_gx mednafen_pce stella2014 a5200 prosystem handy mednafen_ngp mednafen_wswan beetle_vb gearcoleco mupen64plus_next pcsx_rearmed melonds"
DL="$HOME/tools/emulatorjs-$VERSION/dl"
MANIFEST="$ROOT/packaging/emulatorjs.sha256"
OUT="$ROOT/.build/emulatorjs"
mkdir -p "$DL"

fetch() { # url name
  [ -s "$DL/$2" ] || curl -fL --retry 3 -s -o "$DL/$2.part" "$1" && { [ -s "$DL/$2.part" ] && mv "$DL/$2.part" "$DL/$2" || true; }
  [ -s "$DL/$2" ] || { echo "download failed: $2" >&2; exit 1; }
}
fetch "$TAR_URL" "emulatorjs-$VERSION.tar.gz"
NAMES=("emulatorjs-$VERSION.tar.gz")
for c in $CORES; do
  for f in "$c-wasm.data" "$c-legacy-wasm.data" "$c.json"; do
    url="$CDN/$f"; [[ "$f" == *.json ]] && url="$CDN/reports/$f"
    fetch "$url" "$f"; NAMES+=("$f")
  done
done
for f in ppsspp-thread-wasm.data ppsspp.json; do
  url="$CDN/$f"; [[ "$f" == *.json ]] && url="$CDN/reports/$f"
  fetch "$url" "$f"; NAMES+=("$f")
done

if [ "${1:-}" = "--make-manifest" ]; then
  (cd "$DL" && sha256sum "${NAMES[@]}") > "$MANIFEST"
  echo "wrote $MANIFEST"
else
  (cd "$DL" && sha256sum -c --quiet "$MANIFEST") || { echo "EmulatorJS checksum mismatch" >&2; exit 1; }
fi

rm -rf "$OUT"; mkdir -p "$OUT/cores" "$DL/src-tree"
tar xzf "$DL/emulatorjs-$VERSION.tar.gz" -C "$DL/src-tree"
SRC="$DL/src-tree/EmulatorJS-$VERSION"
cp -r "$SRC/data/src" "$SRC/data/compression" "$SRC/data/localization" "$OUT/"
cp "$SRC/data/loader.js" "$SRC/data/emulator.css" "$SRC/LICENSE" "$OUT/"
cp "$DL"/*-wasm.data "$OUT/cores/"
mkdir -p "$OUT/cores/reports"; cp "$DL"/*.json "$OUT/cores/reports/"
# The loader wants emulator.min.js / emulator.min.css; build them from the plain sources in the loader's order.
(cd "$OUT/src" && cat emulator.js nipplejs.js shaders.js storage.js gamepad.js GameManager.js socket.io.min.js compression.js) > "$OUT/emulator.min.js"
cp "$OUT/emulator.css" "$OUT/emulator.min.css"
printf '{"version":"%s","current_version":%s}\n' "$VERSION" 999999 > "$OUT/version.json"
# Offline patches: no update check and no fallback download from the EmulatorJS servers.
sed -i 's#https://cdn.emulatorjs.org/stable/data/version.json#/ejs/version.json#' "$OUT/emulator.min.js" "$OUT/src/emulator.js"
sed -i 's#https://cdn.emulatorjs.org/\${version}/data/\${corePath}#cores/not-bundled-\${version}-\${corePath}#' "$OUT/emulator.min.js" "$OUT/src/emulator.js"
if grep -E "(fetch|downloadFile)\((\`|\")https?://" "$OUT/emulator.min.js" >/dev/null; then echo "an external fetch is left in EmulatorJS" >&2; exit 1; fi
cat > "$OUT/SLNAS-NOTICE.txt" <<NOTE
EmulatorJS $VERSION (GPL-3.0, see LICENSE) bundled unmodified except for two offline patches:
the update check and the fallback core download from cdn.emulatorjs.org were redirected to this server.
Emulator cores are libretro projects built by EmulatorJS; each core keeps its own license (see https://emulatorjs.org).
NOTE
echo "EmulatorJS assembled in $OUT ($(du -sh "$OUT" | cut -f1))"
