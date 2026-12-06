#!/usr/bin/env bash
# Installs the latest Better Review release to /Applications:
#
#   curl -fsSL https://raw.githubusercontent.com/loukotal/better-review-app/main/scripts/install.sh | bash
#
# Downloads the release's app archive, checks it against the published SHA-256, and copies it
# into place. Later versions install themselves from inside the app (Settings → Updates).
set -euo pipefail

REPO="loukotal/better-review-app"
APP="Better Review.app"

[[ "$(uname -s)" == "Darwin" ]] || { echo "Better Review's desktop app is for macOS." >&2; exit 1; }

say() { printf '\033[1m==> %s\033[0m\n' "$*"; }

say "Finding the latest release"
api="$(curl -fsSL -H 'Accept: application/vnd.github+json' "https://api.github.com/repos/$REPO/releases/latest")"
zip_url="$(printf '%s' "$api" | grep -o '"browser_download_url": *"[^"]*-macos\.zip"' | head -1 | sed 's/.*"\(https[^"]*\)"/\1/')"
[[ -n "$zip_url" ]] || { echo "No macOS build found in the latest release." >&2; exit 1; }
echo "$zip_url"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
say "Downloading"
curl -fL --progress-bar -o "$tmp/app.zip" "$zip_url"
curl -fsSL -o "$tmp/app.zip.sha256" "$zip_url.sha256"
want="$(awk '{print $1}' "$tmp/app.zip.sha256")"
have="$(shasum -a 256 "$tmp/app.zip" | awk '{print $1}')"
[[ "$want" == "$have" ]] || { echo "Checksum mismatch: the download is corrupt or tampered with." >&2; exit 1; }
ditto -x -k "$tmp/app.zip" "$tmp/out"
codesign --verify --deep --strict "$tmp/out/$APP"

dest=/Applications
[[ -w "$dest" ]] || { dest="$HOME/Applications"; mkdir -p "$dest"; }
say "Installing to $dest"
osascript -e 'tell application id "dev.betterreview.desktop" to quit' >/dev/null 2>&1 || true
for _ in {1..20}; do pgrep -f "$APP/Contents/MacOS/better-review" >/dev/null || break; sleep 0.5; done
rm -rf "${dest:?}/$APP"
ditto "$tmp/out/$APP" "$dest/$APP"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$dest/$APP" 2>/dev/null || true

command -v node >/dev/null || echo "Note: Better Review needs Node.js 24+ (brew install node)." >&2
command -v gh >/dev/null || echo "Note: Better Review needs the GitHub CLI, signed in (brew install gh && gh auth login)." >&2
open "$dest/$APP"
say "Installed $dest/$APP. It lives in the menu bar when its window is closed."
