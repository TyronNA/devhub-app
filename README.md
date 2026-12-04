# Dev Hub

One lightweight window for Claude Code and Codex sessions across many repos — and the same page on your phone.

- **One binary** (Rust): an HTTP server that speaks the chat protocol, plus a native window
  (`tao` + `wry`, the layers under Tauri) that loads that page in the OS WebView.
- **One UI** for desktop and phone: `web/chat.js` renders the transcript, `web/bridge.js` carries it
  over SSE (down) and POST (up). The phone logs in with a passcode; the desktop window gets a
  one-time loopback key.
- **Codex** (and a second Codex account under its own `CODEX_HOME`) runs one `codex exec --json`
  per turn; Codex assigns the session id mid-stream, so the hub rekeys the session from a
  `pending:` placeholder. Compaction goes through `codex app-server` — `/compact` sent to `exec`
  is only a prompt.
- **No Node, no Electron, no VS Code.** Measured on macOS: ~164 MB for the app process plus
  ~100 MB of WebKit helpers, against ~1.4 GB for the VS Code window it replaces. The `claude` CLI
  processes cost the same either way (~200–300 MB each, reclaimed after `idleMinutes`).

## Run

```bash
cargo build --release
./target/release/devhub            # window
./target/release/devhub --headless # server only (phone / remote)

scripts/bundle-macos.sh            # dist/Dev Hub.app + zip (ad-hoc signed)
INSTALL=1 scripts/bundle-macos.sh  # …and copy into ~/Applications
UNIVERSAL=1 scripts/bundle-macos.sh  # arm64 + x86_64 (needs the x86_64 rustup target)
```

The release profile is LTO + one codegen unit + stripped: 3.2 MB binary, 1.5 MB zipped app.
The icon is drawn by `scripts/make-icon.py` (Pillow) and committed as `assets/AppIcon.icns`, so
bundling needs no Python.

Data lives in `~/Library/Application Support/devhub` (macOS) or `~/.local/share/devhub` (Linux).
On first run it imports `devHub.*` settings plus `workspaces.json`/`sessions.json` from the old
VS Code extension — copied, never shared, so both can run side by side (port 39643 vs 39642).

## Layout

```
src/hub.rs       the actor that owns all state: sessions, clients, queues, permissions, processes
src/server.rs    HTTP routes, passcode login, SSE, media file gate
src/claude/      process (one long-lived CLI per session), stream-json parser, history scan, accounts
src/codex/       exec per turn + app-server compaction, live/rollout parsers, history scan, model catalog
src/window.rs    native window + Edit menu (WKWebView has no Cmd+C/V without one)
web/             chat.js / chat.css from the extension unchanged; bridge.js / mobile.css add the app-only drawer actions
tests/e2e/       real binary + fake CLI over HTTP: `node tests/e2e/run.js target/debug/devhub`
```

## Status

Claude and Codex (both accounts). Agents, the ports view and the git status chip are not ported
yet. Codex config lives under `codex` / `codexBiz` in `config.json`, imported once from the
extension's `devHub.codex.*` settings.

## License

[PolyForm Noncommercial 1.0.0](LICENSE.md): free for personal, non-commercial use. Using it for
work or any commercial purpose needs a commercial license — open an issue to ask.
Contributions require [CLA.md](CLA.md).
