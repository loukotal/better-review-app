#!/usr/bin/env bash
# Renders assets/AppIcon.png (1024²): an ASCII diff in a dark macOS-style rounded square.
set -euo pipefail
cd "$(dirname "$0")/.."
FONT=assets/IBMPlexMono-Medium.ttf
magick -size 1024x1024 xc:none \
  -fill '#0f0f10' -draw "roundrectangle 100,100 924,924 185,185" \
  -fill none -stroke '#2a2a2e' -strokewidth 6 -draw "roundrectangle 103,103 921,921 182,182" -stroke none \
  -font "$FONT" -pointsize 210 \
  -fill '#ff6b6b' -annotate +245+468 '- br' \
  -fill '#4ade80' -annotate +245+708 '+ br' \
  assets/AppIcon.png
# macOS .icns from the PNG (iconutil on a Mac, ImageMagick elsewhere).
if command -v iconutil >/dev/null; then
  set=$(mktemp -d)/AppIcon.iconset; mkdir -p "$set"
  for s in 16 32 128 256 512; do
    magick assets/AppIcon.png -resize ${s}x${s} "$set/icon_${s}x${s}.png"
    magick assets/AppIcon.png -resize $((s*2))x$((s*2)) "$set/icon_${s}x${s}@2x.png"
  done
  iconutil -c icns "$set" -o assets/AppIcon.icns
else
  # Write the ICNS container directly: PNG-payload entries keyed by OSType.
  tmp=$(mktemp -d)
  for s in 32 64 128 256 512 1024; do magick assets/AppIcon.png -resize ${s}x${s} "$tmp/$s.png"; done
  python3 - "$tmp" <<'PY'
import struct, sys
d = sys.argv[1]
entries = [(b"ic11", 32), (b"ic12", 64), (b"ic07", 128), (b"ic13", 256), (b"ic08", 256), (b"ic14", 512), (b"ic09", 512), (b"ic10", 1024)]
body = b"".join(t + struct.pack(">I", 8 + len(data)) + data for t, data in ((t, open(f"{d}/{s}.png", "rb").read()) for t, s in entries))
open("assets/AppIcon.icns", "wb").write(b"icns" + struct.pack(">I", 8 + len(body)) + body)
PY
fi
echo "assets/AppIcon.png, assets/AppIcon.icns"
