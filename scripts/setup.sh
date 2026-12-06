#!/usr/bin/env bash
# One-time setup: fetch the pinned better-review server, install its dependencies and the
# Microsandbox runtime the AI review agent runs its tools in.
set -euo pipefail
cd "$(dirname "$0")/.."
git submodule update --init --recursive
command -v node >/dev/null || { echo "Node.js 24+ is required (brew install node)"; exit 1; }
command -v pnpm >/dev/null || { echo "pnpm 11+ is required (corepack enable pnpm, or brew install pnpm)"; exit 1; }
command -v gh >/dev/null || { echo "GitHub CLI is required (brew install gh && gh auth login)"; exit 1; }
(cd server && pnpm install && pnpm setup:microsandbox)
echo "Done. Run: cargo run --release   (or scripts/install-macos.sh to install the app)"
