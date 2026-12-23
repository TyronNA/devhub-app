# CLAUDE.md

Dev Hub as a standalone Rust app (`~/Applications/Dev Hub.app`): one binary = HTTP server speaking
the chat protocol + a native `tao` window embedding Chromium (CEF) loading that page. The phone opens the same page on
port **39643**. It replaced the VS Code extension `~/Projects/devhub-vscode` (retired 2026-12-04,
port 39642). `README.md` maps every file — read it first. Shipping → skill `release`.
The desktop side must stay a native app with its own window, icon and menu. Owner's call: never propose opening it in
a Chrome/`--app`/browser window. Swapping the engine (CEF/Electron) is fine if the result is still a bundled app.

## Commands

```bash
cargo build && cargo test                     # debug build + unit tests in src/**
node tests/e2e/run.js target/debug/devhub     # real binary + fake claude/codex over HTTP
DEBUG=1 scripts/bundle-macos.sh               # try the window: target/debug/devhub alone has no Chromium
```

## Traps

- Chats here are usually child processes of the running app: quitting/restarting it kills the session.
- The installed app runs under LaunchAgent `local.devhub.app` (a crash relaunches it, ⌘Q does not); its
  stderr is `~/Library/Application Support/devhub/devhub/devhub.log` — read that first when it misbehaves.
- `web/*` is `include_str!`'d: a CSS/JS change needs a rebuild + app restart, not a page reload.
- `~/Library/Application Support/devhub/devhub/{workspaces,sessions}.json` are held in memory by the
  running app — edits to the files get overwritten. Change projects through the app or `/api/msg`
  (cookie `devhub_mobile` = contents of `devhub/mobile-token`).
- `web/chat.js` has diverged from the extension's copy; `bridge.js` fakes the VS Code webview API.
- `chat.js` runs on old iOS WebKit (no RegExp lookbehind); DOM via `createElement` only, never `innerHTML`.
- Mobile/iOS layout is unverified on a real device unless the owner confirms — say so.
- Unlock Mac (`src/unlock.rs`): screensharingd drops key presses for 2 s after the screen wakes, and closing the
  viewer connection locks the Mac again at once ⇒ keep the 3.5 s wait and `hold()`. A live test needs a locked screen.
- A Claude permission request must always be answered (deny on close/timeout) — the CLI blocks on it.
- Windows x64 is built and smoke-tested only by CI: never claim its window works. New platform forks go in `src/sys.rs`,
  and the Mac/Windows table in `README.md` (Get started) is the one place that lists the differences.
- Other agent sessions share this working tree: re-check `git status` before committing.

## Conventions

- Dense code style; comments in Vietnamese, non-obvious why only. Match it.
- Commit subjects: capitalised English sentence, no version prefix.
- Remote `git@github.com:TyronNA/devhub-app.git` (personal account TyronNA).
