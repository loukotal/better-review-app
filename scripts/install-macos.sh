#!/usr/bin/env bash
# Builds "Better Review.app" (app icon, bundled review server, betterreview:// links) and installs
# it to /Applications.
#
#   scripts/install-macos.sh            build, install, open
#   scripts/install-macos.sh --dmg      also write dist/BetterReview-<version>.dmg
#   scripts/install-macos.sh --no-open  install without launching
#   scripts/install-macos.sh --bundle-only   build dist/Better Review.app and stop
#   scripts/install-macos.sh --microsandbox  use the Microsandbox microVM for AI tools instead of
#                                            macOS's built-in sandbox (+~200 MB)
#   scripts/install-macos.sh --universal     one app for Apple Silicon and Intel (releases)
#   scripts/install-macos.sh --zip      also write dist/BetterReview-<version>-macos.zip (+ .sha256),
#                                       the asset the in-app updater installs
#
# Signing: ad hoc by default. With SIGN_IDENTITY="Developer ID Application: … (TEAMID)" every
# executable is signed with the hardened runtime and a secure timestamp, ready for notarization
# (see .github/workflows/release.yml).
#
# The review server is staged from the pinned `server/` submodule with only its production
# dependencies (plus tsx), so the installed app doesn't depend on this checkout.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$(pwd)"

DMG=0 ZIP=0 OPEN=1 INSTALL=1 SANDBOX=native UNIVERSAL=0
SIGN_IDENTITY="${SIGN_IDENTITY:--}"
for arg in "$@"; do
  case "$arg" in
    --dmg) DMG=1 ;;
    --zip) ZIP=1 ;;
    --universal) UNIVERSAL=1 ;;
    --no-open) OPEN=0 ;;
    --bundle-only) INSTALL=0 OPEN=0 ;;
    --microsandbox) SANDBOX=microsandbox ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

MAC=0; [[ "$(uname -s)" == "Darwin" ]] && MAC=1
if [[ $MAC == 0 && "${BR_ALLOW_NON_MAC:-}" != 1 ]]; then
  echo "This installer is for macOS." >&2; exit 1
fi

step() { printf '\n\033[1m==> %s\033[0m\n' "$*"; }
need() { command -v "$1" >/dev/null || { echo "$2" >&2; exit 1; }; }

step "Checking tools"
need cargo "Rust is required: https://rustup.rs"
need node "Node.js 24+ is required: brew install node"
need pnpm "pnpm 11+ is required: corepack enable pnpm (or brew install pnpm)"
need gh "GitHub CLI is required: brew install gh && gh auth login"
NODE_MAJOR="$(node -p 'process.versions.node.split(".")[0]')"
(( NODE_MAJOR >= 24 )) || { echo "Node.js 24+ is required (found $(node -v))" >&2; exit 1; }
gh auth status >/dev/null 2>&1 || echo "warning: gh is not signed in; run: gh auth login" >&2

APP_NAME="Better Review"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' app/Cargo.toml | head -1)"
DIST="$ROOT/dist"
BUNDLE="$DIST/$APP_NAME.app"
STAGE="$DIST/stage"

step "Fetching the review server"
git submodule update --init --recursive

step "Building the app (release)"
if [[ $UNIVERSAL == 1 ]]; then
  rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
  cargo build --release --target aarch64-apple-darwin
  cargo build --release --target x86_64-apple-darwin
  mkdir -p target/universal
  lipo -create -output target/universal/better-review \
    target/aarch64-apple-darwin/release/better-review target/x86_64-apple-darwin/release/better-review
  APP_BIN=target/universal/better-review
else
  cargo build --release
  APP_BIN=target/release/better-review
fi

step "Staging the review server (production dependencies only)"
rm -rf "$STAGE" && mkdir -p "$STAGE/server"
git -C server archive HEAD | tar -x -C "$STAGE/server"
# tsx runs the TypeScript server; it is a dev dependency upstream, so make it a runtime one here.
(cd "$STAGE/server" && node -e '
  const fs = require("fs");
  const tsx = require("./package.json").devDependencies.tsx;
  const p = "packages/better-review/package.json";
  const j = JSON.parse(fs.readFileSync(p));
  j.dependencies.tsx = tsx;
  fs.writeFileSync(p, JSON.stringify(j, null, 2));
')
# A universal app needs the server's native helpers (esbuild, used by tsx) for both CPUs.
if [[ $UNIVERSAL == 1 ]]; then
  printf '\nsupportedArchitectures:\n  os: [darwin]\n  cpu: [arm64, x64]\n' >> "$STAGE/server/pnpm-workspace.yaml"
fi
(cd "$STAGE/server" && pnpm install --prod --no-frozen-lockfile --ignore-scripts --filter "better-review..." --reporter=silent)
# Drop what only development uses: source maps, type declarations, docs, effect's TypeScript
# sources (dist is what runs), the native TypeScript compiler (a type-only peer of tRPC) and the
# web front end. Roughly 370 MB → 215 MB, and → ~110 MB without Microsandbox.
(cd "$STAGE/server" && {
  find node_modules -type f \( -name '*.map' -o -name '*.d.ts' -o -name '*.d.mts' -o -name '*.d.cts' -o -name '*.md' -o -name '*.markdown' \) -delete
  rm -rf node_modules/.pnpm/effect@*/node_modules/effect/src node_modules/.pnpm/@typescript+typescript-* packages/web
  # The native sandbox (Seatbelt) never loads Microsandbox, so leave its VM runtime out.
  if [[ $SANDBOX == native ]]; then rm -rf node_modules/.pnpm/@superradcompany+microsandbox-*; fi
  # pnpm's links to what was just removed would dangle, and a bundle with dangling links fails
  # `codesign --verify` (the install script and the in-app updater both check it).
  find node_modules -type l ! -exec test -e {} \; -print -delete | sed 's/^/removed dangling link: /'
  printf '%s\n' "$SANDBOX" > .sandbox
})
echo "server: $(du -sh "$STAGE/server" | cut -f1)"

if [[ $SANDBOX == microsandbox ]]; then
  step "Preparing the AI review sandbox runtime (~/.microsandbox)"
  (cd "$STAGE/server/packages/better-review" && node scripts/setup-microsandbox.mjs) \
    || echo "warning: Microsandbox setup failed; AI reviews will not start until it succeeds" >&2
fi

step "Assembling $APP_NAME.app"
rm -rf "$BUNDLE"
mkdir -p "$BUNDLE/Contents/MacOS" "$BUNDLE/Contents/Resources"
cp "$APP_BIN" "$BUNDLE/Contents/MacOS/better-review"
cp assets/AppIcon.icns "$BUNDLE/Contents/Resources/AppIcon.icns"
mv "$STAGE/server" "$BUNDLE/Contents/Resources/server"
rm -rf "$STAGE"
cat > "$BUNDLE/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>$APP_NAME</string>
  <key>CFBundleDisplayName</key><string>$APP_NAME</string>
  <key>CFBundleIdentifier</key><string>dev.betterreview.desktop</string>
  <key>CFBundleExecutable</key><string>better-review</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>CFBundleURLTypes</key>
  <array><dict>
    <key>CFBundleURLName</key><string>dev.betterreview.desktop</string>
    <key>CFBundleURLSchemes</key><array><string>betterreview</string></array>
  </dict></array>
</dict></plist>
PLIST

if [[ $MAC == 1 && "$SIGN_IDENTITY" == "-" ]]; then
  step "Signing (ad hoc)"
  codesign --force --deep --sign - "$BUNDLE"
  codesign --verify --deep --strict "$BUNDLE"
elif [[ $MAC == 1 ]]; then
  step "Signing with $SIGN_IDENTITY"
  # Notarization needs every Mach-O inside the bundle signed with the hardened runtime, inner
  # code first.
  while IFS= read -r -d '' f; do
    if file -b "$f" | grep -q 'Mach-O'; then
      codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$f"
    fi
  done < <(find "$BUNDLE/Contents/Resources" -type f \( -perm -u+x -o -name '*.node' -o -name '*.dylib' \) -print0)
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$BUNDLE"
  codesign --verify --deep --strict --verbose=2 "$BUNDLE"
fi

LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
if [[ $INSTALL == 1 && $MAC == 1 ]]; then
  step "Installing to /Applications"
  # Quit a running copy (it owns the server's database locks) before replacing it.
  osascript -e 'tell application id "dev.betterreview.desktop" to quit' >/dev/null 2>&1 || true
  for _ in {1..20}; do pgrep -f "$APP_NAME.app/Contents/MacOS/better-review" >/dev/null || break; sleep 0.5; done
  pkill -f "$APP_NAME.app/Contents/MacOS/better-review" 2>/dev/null || true
  rm -rf "/Applications/$APP_NAME.app"
  ditto "$BUNDLE" "/Applications/$APP_NAME.app"
  # Registers the icon and betterreview:// links (Raycast quicklinks) with Launch Services.
  "$LSREGISTER" -f "/Applications/$APP_NAME.app" 2>/dev/null || true
  echo "Installed /Applications/$APP_NAME.app"
fi

if [[ $DMG == 1 && $MAC == 1 ]]; then
  step "Writing the disk image"
  IMG="$DIST/dmg"
  rm -rf "$IMG" && mkdir -p "$IMG"
  ditto "$BUNDLE" "$IMG/$APP_NAME.app"
  ln -s /Applications "$IMG/Applications"
  OUT="$DIST/BetterReview-$VERSION.dmg"
  rm -f "$OUT"
  hdiutil create -volname "$APP_NAME" -srcfolder "$IMG" -ov -format UDZO "$OUT" >/dev/null
  rm -rf "$IMG"
  echo "Wrote $OUT"
fi

if [[ $ZIP == 1 && $MAC == 1 ]]; then
  step "Writing the update archive"
  OUT="$DIST/BetterReview-$VERSION-macos.zip"
  rm -f "$OUT"
  ditto -c -k --keepParent "$BUNDLE" "$OUT"
  (cd "$DIST" && shasum -a 256 "$(basename "$OUT")" > "$(basename "$OUT").sha256")
  echo "Wrote $OUT"
fi

if [[ $OPEN == 1 && $MAC == 1 ]]; then
  open "/Applications/$APP_NAME.app"
fi
echo
echo "Done. The app lives in the menu bar when its window is closed."
