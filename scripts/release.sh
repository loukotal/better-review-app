#!/usr/bin/env bash
# Cuts a release: bumps the app version, commits, tags v<version> and pushes. The Release
# workflow then builds, signs (if configured) and publishes it; running apps offer the update.
#
#   scripts/release.sh 0.2.0
set -euo pipefail
cd "$(dirname "$0")/.."

version="${1:-}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "usage: scripts/release.sh <major.minor.patch>" >&2; exit 2; }
[[ -z "$(git status --porcelain)" ]] || { echo "Commit or stash your changes first." >&2; exit 1; }
[[ "$(git rev-parse --abbrev-ref HEAD)" == main ]] || { echo "Release from main." >&2; exit 1; }
git pull --ff-only

perl -0pi -e "s/^version = \"[^\"]*\"/version = \"$version\"/m" app/Cargo.toml
env -u RUSTUP_TOOLCHAIN cargo update -p better-review-desktop --offline >/dev/null 2>&1 || env -u RUSTUP_TOOLCHAIN cargo metadata --format-version 1 >/dev/null
git commit -am "Release $version"
git tag "v$version"
git push origin main "v$version"
echo "Pushed v$version. Follow the build: gh run watch \$(gh run list --workflow release.yml --limit 1 --json databaseId -q '.[0].databaseId')"
