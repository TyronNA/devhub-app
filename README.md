# Dev Hub

**Run Claude Code and Codex across all your repos from one native Mac window, and keep the conversation going from your phone.**

[![CI](https://github.com/TyronNA/devhub-app/actions/workflows/ci.yml/badge.svg)](https://github.com/TyronNA/devhub-app/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/TyronNA/devhub-app?include_prereleases)](https://github.com/TyronNA/devhub-app/releases)
![macOS](https://img.shields.io/badge/macOS-Apple%20silicon-111111?logo=apple)
![Windows](https://img.shields.io/badge/Windows-x64%20experimental-0078D4)
![Rust](https://img.shields.io/badge/Rust-2024-dea584?logo=rust)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/card-hero-dark.png">
  <img src="docs/images/card-hero-light.png" alt="Without Dev Hub: an editor window per repo, about 1 GB. With Dev Hub: one native app starts the claude or codex CLI in each repo, and the same chat shows in the window and on your phone. 257 MB measured, a 4.7 MB Rust binary, no API keys, the phone page stays on your LAN.">
</picture>

<p align="center"><img src="docs/images/desktop.png" width="820" alt="Dev Hub on macOS: workspaces, projects and chats in the left tree; a Claude chat with tool calls, a table and an Allow / Deny card on the right; context and quota rings by the prompt box"></p>

> Unofficial and community-built. Not affiliated with or endorsed by Anthropic or OpenAI. "Claude" and
> "Claude Code" are trademarks of Anthropic; "Codex" is a trademark of OpenAI. Dev Hub drives the
> `claude` / `codex` CLIs on your machine with your own login. It has no account or API key of its own.

## Get started

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/card-start-dark.png">
  <img src="docs/images/card-start-light.png" alt="Four steps: download the zip from Releases or build it with scripts/bundle-macos.sh; drag Dev Hub.app into Applications and open it with right-click, Open; sign in with claude auth login (Codex optional); then add a project from the folder button and start a chat.">
</picture>

Needs the [Claude Code CLI](https://claude.com/claude-code) signed in with a plan that includes Claude Code.
The [Codex CLI](https://developers.openai.com/codex/cli) is optional.

| | macOS, Apple silicon | Windows 10/11 x64 (experimental) |
|---|---|---|
| State | in daily use | built and smoke-tested in CI only; the window has not been run on a real desktop yet |
| Install | drag **Dev Hub.app** into Applications, right-click → **Open** once | unzip anywhere, run `DevHub\devhub.exe`; not signed, so SmartScreen warns |
| Start at login | `scripts/launch-agent.sh install`, relaunches after a crash | `scripts\autostart-windows.ps1 install <path to devhub.exe>`, no relaunch |
| Close / quit | × hides it, the Dock icon brings it back; ⌘Q quits | × minimises to the taskbar; Ctrl+Q quits |
| `config.json` | `~/Library/Application Support/devhub/` | `%APPDATA%\devhub\` |
| Log | `devhub/devhub.log` in that folder | `devhub\devhub.log` in that folder |
| Commands, terminal | your login shell | PowerShell |
| Missing | | notifications, Unlock Mac, ports grouped by project |

<details>
<summary>macOS says the app "cannot be opened" or "is damaged"?</summary>

Release builds are not notarized. Right-click → **Open** once, or clear the quarantine flag:

```bash
xattr -dr com.apple.quarantine "/Applications/Dev Hub.app"
```
</details>

<details>
<summary>Coming from the Dev Hub VS Code extension?</summary>

On first run the app copies the extension's `devHub.*` settings, workspaces and chats. Both can run side
by side (port 39643 here, 39642 there); nothing syncs after that first copy.
</details>

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/card-flow-dark.png">
  <img src="docs/images/card-flow-light.png" alt="You type in the window or on the phone. Dev Hub queues the prompt if a turn is running, then starts the claude or codex CLI in the project folder, so its instruction files apply. The reply streams back with images and video inline. Approval requests become Allow or Deny cards; anything unanswered is denied so the CLI never hangs.">
</picture>

## What you get

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/card-features-dark.png">
  <img src="docs/images/card-features-light.png" alt="Features: every project in one window with tabs and keyboard switching; images and video inline; a prompt queue that survives restarts; context and quota rings; Claude and Codex including a second Codex account; and built-in dev tools: ports, git, bots, VPN, 2FA codes and a command runner.">
</picture>

## On your phone

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/card-phone-dark.png">
  <img src="docs/images/card-phone-light.png" alt="Three steps: put a passcode and lan: true in config.json, restart Dev Hub (port 39643), open the URL on a phone and enter the passcode. The passcode is the only guard; away from home use a tunnel you trust.">
</picture>

<p align="center">
  <img src="docs/images/mobile-chat.png" width="240" alt="Phone: the same chat with an Allow / Deny card">
  &nbsp;&nbsp;
  <img src="docs/images/mobile-history.png" width="240" alt="Phone: the history drawer across projects">
</p>

## Permissions: read this

Dev Hub inherits your global Claude config. If `~/.claude/settings.json` auto-approves tools, they run
**without asking**, here as well as in a terminal. Set `claude.permissionMode` in `config.json` to make
unlisted tools ask in the chat. Codex runs with `approvalPolicy: never` and edits the
project folder under `codex.sandbox` (`workspace-write` by default, `read-only` for analysis only).

## Try it without an account

```bash
cargo build
node scripts/demo.js        # real binary + a scripted fake claude, sample projects in a temp dir
```

Open the URL it prints (passcode `1234`). The screenshots above were taken from it.

## Under the hood

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/card-arch-dark.png">
  <img src="docs/images/card-arch-light.png" alt="One Rust binary: the native window (tao + Chromium via CEF) and the phone load the same page from the same HTTP server, over SSE down and POST up. The hub actor owns all state and runs one long-lived claude process per chat, and reuses a Codex app-server for follow-up turns.">
</picture>

One lightweight window for Claude Code and Codex sessions across many repos — and the same page on your phone.

- **One binary** (Rust): an HTTP server that speaks the chat protocol, plus a native window
  (`tao` + Chromium via CEF) that loads that page. WKWebView leaked graphics memory (~300 MB/h while
  streaming, only freed by killing its WebContent process), so the window embeds Chromium instead.
- **One UI** for desktop and phone: `web/chat.js` renders the transcript, `web/bridge.js` carries it
  over SSE (down) and POST (up). The phone logs in with a passcode; the desktop window gets a
  one-time loopback key.
- **Codex** (and a second Codex account under its own `CODEX_HOME`) streams replies through `codex app-server`.
  Follow-up turns reuse the thread and process. Idle processes expire after ten minutes, and older
  chats resume from disk. Compaction uses `thread/compact/start`.
- **No Node, no Electron, no VS Code.** Measured on macOS (2026-12-08, fresh window, debug build):
  257 MB across the app and its Chromium helpers, against 1,083 MB across the 12 processes of
  VS Code. The bundle is ~300 MB, almost all of it the CEF framework. The `claude`/`codex` CLI processes cost the same
  either way (~200–400 MB each, reclaimed after the idle timeout).

### Build and run

```bash
cargo build --release              # first build downloads CEF (~300 MB) into .cef/ (CEF_PATH, .cargo/config.toml)
./target/release/devhub --headless # server only (phone / remote)

scripts/bundle-macos.sh            # dist/Dev Hub.app + zip, signed (see below) — the window needs the bundle:
                                   # CEF loads from Contents/Frameworks, helpers are `devhub Helper (…).app`
DEBUG=1 scripts/bundle-macos.sh    # same from the debug build, to try the window quickly
INSTALL=1 scripts/bundle-macos.sh  # …and copy into ~/Applications
scripts/launch-agent.sh install    # LaunchAgent: start at login, relaunch after a crash
```

On Windows x64, `powershell -File scripts\bundle-windows.ps1` → `dist\DevHub\` + zip (devhub.exe, devhub-helper.exe
and the CEF runtime side by side). Most platform differences live in `src/sys.rs`.

On macOS the app stays up when its window closes: × / ⌘W only hide it (the Dock icon brings it
back), so the phone and running turns keep going. ⌘Q quits, asking first if a chat is running;
every exit path writes the store and stops the CLIs. A clean ⌘Q exits 0 and launchd leaves it
alone; a crash or a panic in the hub (exit 70) is relaunched. Opening a second copy while one is
up only brings the first window forward (loopback `POST /api/show`) and exits. Launched from
Finder or launchd, stderr goes to `devhub/devhub.log` (rotated at 5 MB, panics included).

The bundle is signed with `SIGN_ID` or the SHA-1 in `~/.config/devhub/sign-identity` when the keychain
holds that identity (an Apple Development certificate is enough), else ad-hoc. A certificate keeps the
designated requirement fixed, so macOS remembers folder access across rebuilds; ad-hoc asks again.

The release profile is LTO + one codegen unit + stripped: a 4.7 MB binary (2026-12-20). The zipped app is ~145 MB, almost all of it CEF.
The icon is drawn by `scripts/make-icon.py` (Pillow) and committed as `assets/AppIcon.icns`, so
bundling needs no Python.

Data lives in the `config.json` folder above (Linux, server only: `~/.local/share/devhub`).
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

### Layout

```
src/hub.rs       the actor that owns all state: sessions, clients, queues, permissions, processes
src/server.rs    HTTP routes, passcode login, SSE, media file gate (Range-aware), sign-out-others
src/store.rs     sessions.json (last 7 days) + sessions-archive.json (older, rewritten ~6 h) / workspaces.json
src/config.rs    config.json + one-time import of the extension's settings
src/claude/      process (one long-lived CLI per session), stream-json parser, history scan, accounts
src/codex/       persistent app-server chat + compaction, live/rollout parsers, history scan, model catalog
src/main.rs      login-shell PATH, log file, hand-over to a running copy, graceful shutdown
src/window.rs    native window, × hides, ⌘Q asks while running, Edit menu (Cmd+C/V go through it), Developer Tools
src/chromium.rs  CEF: init + message pump on tao's loop, NSApp patched for CrAppProtocol, `devhub-ipc:` popups
src/bin/devhub-helper.rs  Chromium child processes (GPU, renderer, network) — copied into the 4 helper apps
src/notify.rs    system notifications as Dev Hub itself; clicking one opens that chat
src/git.rs       git chip: dirty files vs HEAD, ahead/behind upstream
src/ports.rs     listening TCP ports grouped by project (lsof; netstat on Windows, one flat group)
src/agents.rs    long-running bots: make status/start/stop/logs + threads from the bot's SQLite
src/vpn.rs       VPN up/down with an OTP spliced into the configured command
src/imgsize.rs   image width/height from the file header, so the web can reserve space before a lazy load
src/sql.rs       read-only SQL pane: config `sql.command` = argv printing TSV (`{env}`/`{sql}` spliced, no shell); hidden when unset
src/quota.rs     Quota page: % left of every plan, from running chats + the CLIs (`get_usage`, `account/rateLimits/read`) + config `quota`
src/term.rs      terminal panel: login shell (Windows: PowerShell) on a PTY, WebSocket /api/term/ws, scrollback kept across page reloads
src/unlock.rs    "Unlock Mac" from the phone: types the login password into the lock screen over local Screen Sharing
src/totp.rs      2FA codes (RFC 6238); secrets in devhub/totp.json, 0600, never sent to a client
src/sys.rs       platform shims: spawning without console windows (Windows PATHEXT), shells, opener, process-tree kill
src/cli.rs       claude/codex version drift vs the npm registry (the app's only Internet call)
web/             chat.js / chat.css forked from the extension (desktop keys, memory fixes); bridge.js fakes the
                 VS Code API over SSE/POST + app-only drawer actions; mobile.css / desktop.css per form factor;
                 vendor/xterm = xterm.js 6.0.0 (one patched line, see server.rs), loaded only when the terminal opens
tests/e2e/       real binary + fake CLI over HTTP: `node tests/e2e/run.js target/debug/devhub`; smoke-windows.js = Windows-only paths
scripts/         bundle-macos.sh, launch-agent.sh, restart-app.sh (relaunch after a release), make-icon.py; bundle-windows.ps1,
                 autostart-windows.ps1; soak*.js = host and page soak over a copy of
                 real data: RSS, heap, DOM, broken images; demo.js + demo-claude.js = sample data + scripted fake CLI
docs/cards/      build.js renders the README cards (light + dark PNG) into docs/images/ with headless Chrome
```

### Status

In daily use on macOS; the VS Code extension it replaces is retired on this machine.

- **Chats:** Claude and Codex (both accounts), queueing, permissions, images, compaction. `maxConcurrentTurns`
  caps running turns per account (main/alt Claude, codex, codex-biz); past it a turn waits and starts itself. Queued
  prompts are written to `devhub/queues.json`; after a restart or crash they come back as a warning
  in their chat when it is opened — shown, never re-sent. A project can run on a second Claude account:
  `claude.altAccountFile` lists its root, and your `claude.executable` wrapper reads the same file.
- **Composer:** unsent text is kept per chat, so it no longer follows you across tabs. Paste or drop
  an image onto the window; ✏️ (on the phone: 📎 → Draw) opens a sketch pad that attaches the drawing,
  or draws over the attached image at its native size.
- **After a turn** (above the composer): a short done / left / needs-you card when the last answer is taller than the
  screen, with *Read from top*; then a row of replies. Outlined ones are suggested for this turn by `claude.labelModel`
  and only fill the box; grey ones are your own `quick` list in the config and send at once.
- **Chat list** (left column, phone drawer): Needs you, then Recent (running chats first, each with its age). With `claude.labelModel` set (e.g.
  `claude-sonnet-5-6`; empty = off) that model names each Claude chat after what it is doing now and writes a one-line state after every turn, and a
  chat whose last answer asks you something moves to Needs you until you reply or press ✓. One extra call per turn
  (~3.5k tokens), on the chat's own account; `claude.labelSkip` lists folders to leave out. Projects are picked in the
  header; the filter box finds older chats.
- **Desktop window:** the chat list pinned as a left column (☰ / ⌘B, drag its edge to resize), a tab
  strip with a short repo tag per tab (drag to reorder; right-click: Close / Others / Right / Left / All),
  Enter sends, ⇧Enter is a newline, ⌘] / ⌘[ go to the next / previous tab, with ⇧ to the next / previous
  running chat. A project can name a Chrome
  profile (Projects → Chrome profile…): links in its chats open in that profile.
- **Tools:** ports, agents, git chip, VPN, 2FA codes, notifications, CLI update check, and a read-only
  SQL pane when `sql` is set in `config.json`.
  Desktop: ⌃` / `>_` opens a terminal panel under the chat (shells live on when it is hidden). Phone: `>_` runs a
  pasted command (one-shot, no PTY/stdin, 5 min cap) in the open project's root with the login shell.
- **Quota** (📊 in the chat list, phone → ⚙): what is left of every plan, 5 hours and week, with reset times. It asks the
  `claude` / `codex` CLIs without starting a turn; a login that does not report its limits shows the numbers from its latest
  chat. Other plans: `"quota": [{"name": "…", "command": ["tool", "usage"]}]` in `config.json`. Lines of
  `group⇥window⇥NN%⇥ISO reset time` (% left, window naming "hour" or "week") become bars; any other output is shown as text.
- **Unlock Mac** (phone → drawer → ⚙, macOS only): types the login password into the lock screen through the Mac's own
  Screen Sharing. Needs Screen Sharing turned on in System Settings (not with `launchctl`) and the login password in the
  Keychain (service `devhub-agent-sudo`, account = your user name); the password is never logged or sent to a client.
  Takes 5–15 s. Anyone who has the passcode can then unlock the Mac, so skip the Keychain item if you don't want that.
- **Phone:** the same page with a swipe drawer and a flat list, used daily as a Home Screen PWA on
  the owner's iPhone. Only the PWA composer gap (24px) was tuned on the device; the rest of the
  layout was checked in an emulated iPhone viewport.
- **Files:** clicking a path to a text file opens a read-only viewer, on the desktop as on the phone
  (`/api/text`: files inside a registered project only, keys/`.env` refused, first 1 MB, `path:line`
  jumps to the line); the desktop viewer has a button to open it externally. Images play inline;
  anything the viewer refuses goes to its default app on the desktop.
- **Not built:** Planner and its `kind:"http"` task agents (dropped; they still start/stop/status),
  Linux packaging.

Codex config lives under `codex` / `codexBiz` in `config.json`, imported once from the
extension's `devHub.codex.*` settings.

## Contributing

Issues and PRs are welcome — start with [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems
privately; see [SECURITY.md](SECURITY.md).

## Support

Dev Hub is free and MIT. If it saves you time, a tip keeps it going:

**USDT on TRON (TRC20):** `TPUmiba6BHzfLQ8HNnyS8H4jjNksmDNg6J`

> Send only USDT, and only on the TRON (TRC20) network. Anything else sent to this address is lost.

A ⭐ on GitHub helps just as much.

## License

[MIT](LICENSE). Use it, fork it, ship it — at home or at work.
