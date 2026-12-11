# Better Review Desktop

A native desktop app for [Better Review](https://github.com/loukotal/better-review), built with
[Rune](https://github.com/anomalyco/rune) (GPU-rendered Rust UI). It keeps the web app's
features (except the Kanban board) and its AI review tools. Code renders in a virtualized,
natively highlighted diff.

## Architecture

```
┌────────────────────────── BetterReview.app ──────────────────────────┐
│  Rust / Rune UI (app/)                                               │
│   • PR list, overview, diff (rune-kit DiffView: virtualized,         │
│     unified/split, word diffs, 80-language highlighting in Rust)     │
│   • AI chat inspector, inline AI findings, reading view, feed        │
│        │  blocking HTTP on Rune's worker pool → AppHandle::update_if │
│        ▼                                                             │
│  better-review server (server/, git submodule) — spawned sidecar     │
│   tRPC (superjson) + REST/SSE review sessions, GitHub outbox,        │
│   pi-ai review agent, Microsandbox tool VM, `gh` for GitHub          │
└──────────────────────────────────────────────────────────────────────┘
```

* **The backend is reused, not rewritten.** The AI stack (pi-ai, durable review engine,
  Microsandbox) and the durable GitHub write outbox are TypeScript. The app runs that server as a
  child process on a random localhost port with a per-launch bearer token. A watchdog stops the
  server when the app exits, even if the app crashes.
* **Speed comes from the Rust side.** Diffs arrive as raw unified patches. The app parses them
  with `rune_kit::diff::parse` and renders only the visible rows. Syntax highlighting runs in
  Rust (`rune-highlights`), with no tokens sent over HTTP. Lockfiles, generated files and
  3k+ line files start collapsed.
* **Wire protocol** (`app/src/api.rs`):
  * tRPC v11, not batched: `GET /api/trpc/<proc>?input={"json":…}` and `POST` for
    mutations.
  * AI chat uses `/api/review/sessions/:id` (`GET` snapshot, `POST` send, `/abort`,
    `/compact`) and `/events` (SSE snapshot plus splice patches, ported from
    `applyReviewUpdate`).

If a dev server from the same checkout is already running (`pnpm start` on :3001), the app
attaches to it instead of competing for its database locks. To point the app at any other
server, set `BETTER_REVIEW_API_URL` and `BETTER_REVIEW_API_TOKEN`.

## Features

* **Pull request list:** review requested, yours, or all; filter, refresh, CI state, draft and
  approval markers. Open any PR by pasting its URL. `AI ▸` on a row starts an AI review in the
  background without opening the PR; the row then shows `AI …` and `AI <findings>` (`AI ↻`
  retries a failed one).
* **PR overview:**
  * description (Markdown), labels, checks, reviews and conversation, with commenting;
  * submit a review (comment, request changes, approve);
  * merge actions (merge, squash, rebase, queue, admin) with GitHub's reasons when blocked;
  * commit list and outdated threads.
* **Changes:**
  * full PR or a single commit, unified or split view, and a file tree that stays in sync
    with scrolling;
  * GitHub review threads inline, with reply and resolve/unresolve;
  * select lines and an inline bar appears under them: **Comment** (`c`) or **Ask AI** (`a`).
    The question box opens inline, and the answer streams in under the code. The exchange
    is also kept in the chat;
  * `j`/`k` move between hunks and `]`/`[` between files. In the full Original diff,
    `n`/`p` cycle through visible unresolved threads and AI findings;
  * `⇧⌘F` filters the file tree by path. Enter opens the first matching file, even if
    collapsed; Esc clears the filter. Filtering does not hide code from the diff;
  * `⌘F` searches the Original diff. **Changed lines only** limits results to additions
    and deletions. `⌘G`/`⇧⌘G` jump to the next/previous result.
* **AI review** (chat pane left of the PR, `⌘I`; drag the divider to resize, double-click to reset):
  * a chat with the PR review agent, which runs its repository tools in a network-less
    Microsandbox VM;
  * the same model selection as the web app: the server's saved choice, or its default (the
    newest GPT "Sol" via OpenAI/Codex, otherwise the newest Claude Opus), at medium reasoning;
  * a searchable picker over every provider's catalog (connected providers first), plus
    variant and reasoning-effort choices; **Start review**, **Order files** and **Adversarial**
    presets; a Simplified Technical English option;
  * tool-call progress, abort and compact, and a cost readout;
  * the agent's `ANNOTATION` findings appear **inline in the diff**, where you can post one
    as a GitHub comment or dismiss it;
  * its suggested review order can be applied to the file list.
* **Reading view:** an AI-condensed diff, with a design, blast-radius, review-focus and unknowns
  report.
* **Comment feed:** comments and reviews across your PRs, with unread state.
* **GitHub writes go through the server's durable outbox:** identity-checked, retried, and
  pinned to the head SHA.

* **Settings:**
  * themes: OpenCode or Neutral (System, Light or Dark appearance), plus Tokyo Night,
    Catppuccin Mocha, Nord, Gruvbox Dark, Dracula, GitHub Light, Solarized Light and
    Rosé Pine Dawn;
  * the code theme: by default it follows the app theme, so Tokyo Night code looks like Tokyo
    Night. You can also pick One Dark, Monokai, GitHub Dark, Ayu Light or any app palette
    that matches the light/dark mode;
  * the code font, from your installed monospace families.

  Both apply live and are kept between launches.

Shortcuts: `⌘B` PR list, `⇧⌘E` file tree, `⇧⌘C` GitHub comments in the diff, `⌘E` reading view, `⌘R` refresh, `⌘1` overview,
`⌘2` changes, `⌘I` AI panel, `⌘K` quick open, `⌘,` settings (again to close), `Esc` closes the comment or Ask AI box.

File paths the AI mentions (`path/to/file.ts:15`) are links to that line in the diff. Images in
descriptions and comments load, including private GitHub attachments.

## Install (macOS)

Better Review needs:

* Node.js 24+ (`brew install node`);
* the GitHub CLI, signed in (`brew install gh && gh auth login`);
* credentials for an AI provider. The app reuses Pi or OpenCode logins, or standard provider
  environment variables.

Install the latest release (Apple Silicon and Intel):

```sh
curl -fsSL https://raw.githubusercontent.com/loukotal/better-review-app/main/scripts/install.sh | bash
```

The script downloads the app from the [latest release](https://github.com/loukotal/better-review-app/releases/latest),
checks its SHA-256, installs it to `/Applications` and opens it. You can also download the
`.dmg` from the release page. If that build isn't notarized, macOS blocks the first launch:
open **System Settings → Privacy & Security** and choose **Open Anyway**.

**Updates:** the app checks GitHub Releases at launch and every few hours. When a new version
is out, **Update to vX** appears above Settings in the sidebar, and **Settings → Updates**
offers **Install and restart**. Installing downloads the new app, checks its SHA-256 and code
signature, and replaces the app after it quits. Once releases are Developer ID-signed, an
update must be signed by the same team. Nothing installs without your click, and the check
can be turned off.

### Build from source

You also need Rust (rustup) and pnpm 11+.

```sh
git clone --recursive https://github.com/loukotal/better-review-app.git
cd better-review-app
scripts/install-macos.sh          # add --dmg to also write dist/BetterReview-<version>.dmg
```

The installer builds a release app and bundles the review server inside it, with production
dependencies only (~160 MB in total), so the app doesn't depend on this checkout. It also:

* installs **Better Review** to `/Applications` with its icon;
* registers the `betterreview://` links;
* launches the app.

The AI agent's repository tools (search, read, its shell) run in macOS's built-in sandbox
(Seatbelt), with better-review's `BETTER_REVIEW_SANDBOX=native` option. They get no network,
read-only access to the PR checkout, and no access to your home directory. Nothing extra is
downloaded. For the stronger VM isolation the web app uses, run the installer with
`--microsandbox` instead: Microsandbox runs each checkout in its own microVM. That adds ~100 MB to
the app and ~100 MB in `~/.microsandbox`.

To update a source build, `git pull` (and `git submodule update` for a newer server), then run
the script again. It quits the running copy first. The first launch asks to allow notifications and the
⌥⇧R shortcut.

`cargo run --release` still works for development, but it runs the bare binary. macOS only
shows the icon, Dock badge and notifications for the installed `.app`. That mode also needs
`scripts/setup.sh` once, to install the server's dependencies in `server/`.

`rust-toolchain.toml` pins the toolchain that Rune requires. Server logs are written to
`~/Library/Application Support/BetterReview/server.log`.

Finder and Dock launches get a minimal `PATH`. The app fills it in from your login shell, so
`node`, `gh` and `git` resolve the same way they do in a terminal.

## Desktop extras

* **Menu bar item:**
  * shows how many reviews are waiting on you, with a menu of those PRs (with a pre-review
    marker), unread comments, quick open, the pre-review toggle, and Quit;
  * the Dock icon carries the same count as a badge;
  * closing the window leaves the app running here, and Settings has **Launch at login**.
* **Notifications:** new review requests, CI failing on your PRs, new comments and reviews,
  and AI reviews that finish while you're in another app. Clicking one opens the PR. Each kind
  can be turned off in Settings. A watcher checks every 90 s and fetches fresh from GitHub
  every 6 min. The first check only records what already exists.
* **Quick open:** press ⌥⇧R anywhere (⌘K or ⌘P in the app). A panel searches your PRs
  (title, repo, number, author), with review requests first, and accepts pasted links. Use ↑↓
  and ↵ to choose and Esc to close. You can change the shortcut with `quickOpenShortcut` in
  `settings.json`; the change applies on the next launch.
* **Background AI pre-review** (Settings, off by default): when someone requests your review,
  the AI review starts right away, at most 2 at a time.
  * Rows show `AI …` while it runs, then `AI <findings>`.
  * You get a notification when it's ready, and the findings are already in the diff when you
    open the PR.
* **Pop-out chat:** ↗ in the AI panel moves the chat into its own window, which stays in sync
  with the main one. Use **Dock in main window** to bring it back.
* **Keyboard review:**
  * `j`/`k` move between hunks and `]`/`[` between files;
  * with lines selected, `c` comments and `a` asks the AI;
  * press `⌘↵` twice to approve; `⌘E` switches to the reading view and `⌘1`/`⌘2` switch tabs;
  * `⌘I` shows the AI panel, `⌘R` refreshes and `⌘K` opens quick open.

## Raycast / links

The app registers a `betterreview://` URL scheme and runs as a single instance. A link opens
the PR in the running window, or launches the app and opens it once the server is up.

Raycast quicklink (*Create Quicklink*):

* **Name:** `br`
* **Link:** `betterreview://open?url={argument}`

Then press ⌥Space, type `br`, press Tab, paste the PR URL and press Enter. These forms all
work: a full PR URL (anchors and `/files` are ignored), `github.com/o/r/pull/N` or `o/r#N`.
From a terminal: `open "betterreview://open?url=<PR URL>"`. `scripts/install-macos.sh` registers
the scheme when it installs the app.

## Releases

`scripts/release.sh 0.2.0` bumps the version in `app/Cargo.toml`, commits, tags `v0.2.0` and
pushes. The [Release workflow](.github/workflows/release.yml) then builds a universal app on a
macOS runner and publishes a GitHub Release with:

* `BetterReview-<version>.dmg`, for manual installs;
* `BetterReview-<version>-macos.zip`, which the install script and the in-app updater use;
* a `.sha256` for each.

Without signing secrets the app is ad-hoc signed. To sign it with a Developer ID and notarize
it, add the repository secrets listed at the top of the workflow file. That needs an Apple
Developer Program membership.

## Development

```sh
cargo run -- https://github.com/owner/repo/pull/123     # open a PR directly
cargo run -- <url> --realtime --snap out.png --at 20 --size 1440x900   # headless screenshot
cargo test
```

Debug builds include Rune's headless tooling (`--snap`, `--tree`, `--script`). Run
`git submodule update --remote server` to move to a newer better-review. The serde types in
`app/src/types.rs` mirror `server/packages/shared/src`.
