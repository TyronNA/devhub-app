# Dev Hub

One lightweight window for Claude Code sessions across many repos — and the same page on your phone.

- **One binary** (Rust): an HTTP server that speaks the chat protocol, plus a native window
  (`tao` + `wry`, the layers under Tauri) that loads that page in the OS WebView.
- **One UI** for desktop and phone: `web/chat.js` renders the transcript, `web/bridge.js` carries it
  over SSE (down) and POST (up). The phone logs in with a passcode; the desktop window gets a
  one-time loopback key.
- **No Node, no Electron, no VS Code.** Measured on macOS: ~164 MB for the app process plus
  ~100 MB of WebKit helpers, against ~1.4 GB for the VS Code window it replaces. The `claude` CLI
  processes cost the same either way (~200–300 MB each, reclaimed after `idleMinutes`).

## Run

```bash
cargo build --release
./target/release/devhub            # window
./target/release/devhub --headless # server only (phone / remote)
```

Data lives in `~/Library/Application Support/devhub` (macOS) or `~/.local/share/devhub` (Linux).
On first run it imports `devHub.*` settings plus `workspaces.json`/`sessions.json` from the old
VS Code extension — copied, never shared, so both can run side by side (port 39643 vs 39642).

## Layout

```
src/hub.rs       the actor that owns all state: sessions, clients, queues, permissions, processes
src/server.rs    HTTP routes, passcode login, SSE, media file gate
src/claude/      process (one long-lived CLI per session), stream-json parser, history scan, accounts
src/window.rs    native window + Edit menu (WKWebView has no Cmd+C/V without one)
web/             chat.js / chat.css / bridge.js / mobile.css — shared with the extension, unchanged
tests/e2e/       real binary + fake CLI over HTTP: `node tests/e2e/run.js target/debug/devhub`
```

## Status

Claude only. Codex, agents and the ports view are not ported yet.

## License

[PolyForm Noncommercial 1.0.0](LICENSE.md): free for personal, non-commercial use. Using it for
work or any commercial purpose needs a commercial license — open an issue to ask.
Contributions require [CLA.md](CLA.md).
