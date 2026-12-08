# Dev Hub

One lightweight window for Claude Code and Codex sessions across many repos — and the same page on your phone.

- **One binary** (Rust): an HTTP server that speaks the chat protocol, plus a native window
  (`tao` + Chromium via CEF) that loads that page. WKWebView leaked graphics memory (~300 MB/h while
  streaming, only freed by killing its WebContent process), so the window embeds Chromium instead.
- **One UI** for desktop and phone: `web/chat.js` renders the transcript, `web/bridge.js` carries it
  over SSE (down) and POST (up). The phone logs in with a passcode; the desktop window gets a
  one-time loopback key.
- **Codex** (and a second Codex account under its own `CODEX_HOME`) runs one `codex exec --json`
  per turn; Codex assigns the session id mid-stream, so the hub rekeys the session from a
  `pending:` placeholder. Compaction goes through `codex app-server` — `/compact` sent to `exec`
  is only a prompt.
- **No Node, no Electron, no VS Code.** Measured on macOS (2026-12-08, fresh window, debug build):
  257 MB across the app and its Chromium helpers, against 1,083 MB across the 12 processes of
  VS Code. The bundle is ~300 MB, almost all of it the CEF framework. The `claude`/`codex` CLI processes cost the same
  either way (~200–400 MB each, reclaimed after `idleMinutes`).

## Run

```bash
cargo build --release              # first build downloads CEF (~300 MB) into .cef/ (CEF_PATH, .cargo/config.toml)
./target/release/devhub --headless # server only (phone / remote)

scripts/bundle-macos.sh            # dist/Dev Hub.app + zip, signed (see below) — the window needs the bundle:
                                   # CEF loads from Contents/Frameworks, helpers are `devhub Helper (…).app`
DEBUG=1 scripts/bundle-macos.sh    # same from the debug build, to try the window quickly
INSTALL=1 scripts/bundle-macos.sh  # …and copy into ~/Applications
scripts/launch-agent.sh install    # LaunchAgent: start at login, relaunch after a crash
```

The window app stays up when its window closes: × / ⌘W only hide it (the Dock icon brings it
back), so the phone and running turns keep going. ⌘Q quits, asking first if a chat is running;
every exit path writes the store and stops the CLIs. A clean ⌘Q exits 0 and launchd leaves it
alone; a crash or a panic in the hub (exit 70) is relaunched. Opening a second copy while one is
up only brings the first window forward (loopback `POST /api/show`) and exits. Launched from
Finder or launchd, stderr goes to `devhub/devhub.log` (rotated at 5 MB, panics included).

The bundle is signed with `SIGN_ID` or the SHA-1 in `~/.config/devhub/sign-identity` when the keychain
holds that identity (an Apple Development certificate is enough), else ad-hoc. A certificate keeps the
designated requirement fixed, so macOS remembers folder access across rebuilds; ad-hoc asks again.

The release profile is LTO + one codegen unit + stripped: 3.7 MB binary, 1.8 MB zipped app.
The icon is drawn by `scripts/make-icon.py` (Pillow) and committed as `assets/AppIcon.icns`, so
bundling needs no Python.

Data lives in `~/Library/Application Support/devhub` (macOS) or `~/.local/share/devhub` (Linux).
On first run it imports `devHub.*` settings plus `workspaces.json`/`sessions.json` from the old
VS Code extension — copied, never shared, so both can run side by side (port 39643 vs 39642).
There is no sync after that: chats are re-discovered from the CLIs' own transcripts every 60 s,
but names, statuses and projects added on the extension side stay there. To move again, quit the
app and copy the two files over (the app holds them in memory and would write its copy back).
`sessions.json` keeps only chats touched in the last 7 days (~200 KB); older ones move to
`sessions-archive.json`, written only when that split is redone. Every status change used to
rewrite the whole 2.7 MB file.
Images pasted into old chats still point into the extension's `globalStorage/…/attachments` —
keep that folder.

## Layout

```
src/hub.rs       the actor that owns all state: sessions, clients, queues, permissions, processes
src/server.rs    HTTP routes, passcode login, SSE, media file gate (Range-aware), sign-out-others
src/store.rs     sessions.json (last 7 days) + sessions-archive.json (older, rewritten ~6 h) / workspaces.json
src/config.rs    config.json + one-time import of the extension's settings
src/claude/      process (one long-lived CLI per session), stream-json parser, history scan, accounts
src/codex/       exec per turn + app-server compaction, live/rollout parsers, history scan, model catalog
src/main.rs      login-shell PATH, log file, hand-over to a running copy, graceful shutdown
src/window.rs    native window, × hides, ⌘Q asks while running, Edit menu (Cmd+C/V go through it), Developer Tools
src/chromium.rs  CEF: init + message pump on tao's loop, NSApp patched for CrAppProtocol, `devhub-ipc:` popups
src/bin/devhub-helper.rs  Chromium child processes (GPU, renderer, network) — copied into the 4 helper apps
src/notify.rs    system notifications as Dev Hub itself; clicking one opens that chat
src/git.rs       git chip: dirty files vs HEAD, ahead/behind upstream
src/ports.rs     listening TCP ports grouped by project (lsof)
src/agents.rs    long-running bots: make status/start/stop/logs + threads from the bot's SQLite
src/vpn.rs       VPN up/down with an OTP spliced into the configured command
src/imgsize.rs   image width/height from the file header, so the web can reserve space before a lazy load
src/totp.rs      2FA codes (RFC 6238); secrets in devhub/totp.json, 0600, never sent to a client
src/cli.rs       claude/codex version drift vs the npm registry (the app's only Internet call)
web/             chat.js / chat.css forked from the extension (desktop keys, memory fixes); bridge.js fakes the
                 VS Code API over SSE/POST + app-only drawer actions; mobile.css / desktop.css per form factor
tests/e2e/       real binary + fake CLI over HTTP: `node tests/e2e/run.js target/debug/devhub`
scripts/         bundle-macos.sh, launch-agent.sh, make-icon.py; soak*.js = host and page soak over a copy of
                 real data: RSS, heap, DOM, broken images
```

## Status

In daily use on macOS; the VS Code extension it replaces is retired on this machine.

- **Chats:** Claude and Codex (both accounts), queueing, permissions, images, compaction. Queued
  prompts are written to `devhub/queues.json`; after a restart or crash they come back as a warning
  in their chat when it is opened — shown, never re-sent.
- **Desktop window:** a pinned workspace → project → chat tree (☰ / ⌘B), a tab strip, Enter sends,
  ⇧Enter is a newline, ⌘⇧] / ⌘⇧[ jump between running chats.
- **Tools:** ports, agents, git chip, VPN, 2FA codes, notifications, CLI update check.
  `>_` runs a pasted command (one-shot, no PTY/stdin, 5 min cap) in the open project's root with the login shell.
- **Phone:** the same page with a swipe drawer and a flat list, used daily as a Home Screen PWA on
  the owner's iPhone. Only the PWA composer gap (24px) was tuned on the device; the rest of the
  layout was checked in an emulated iPhone viewport.
- **Files:** clicking a path opens it in its default app on the desktop. On the phone, images and
  video play inline and text files open in a read-only sheet (`/api/text`: files inside a registered
  project only, keys/`.env` refused, first 1 MB, `path:line` jumps to the line).
- **Not built:** Planner and its `kind:"http"` task agents (dropped; they still start/stop/status),
  Linux packaging.

Codex config lives under `codex` / `codexBiz` in `config.json`, imported once from the
extension's `devHub.codex.*` settings.

## License

[PolyForm Noncommercial 1.0.0](LICENSE.md): free for personal, non-commercial use. Using it for
work or any commercial purpose needs a commercial license — open an issue to ask.
Contributions require [CLA.md](CLA.md).
