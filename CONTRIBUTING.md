# Contributing to Dev Hub

Thanks for taking a look. Bug reports, small fixes and well-scoped features are all welcome.

## Before you start

| You want to… | Do this |
|---|---|
| 🐞 Report a bug | Open a [bug report](https://github.com/TyronNA/devhub-app/issues/new?template=bug_report.md) with the app version, `claude --version` and the log |
| 💡 Suggest a feature | Open a [feature request](https://github.com/TyronNA/devhub-app/issues/new?template=feature_request.md) first, so we can agree on the shape before you write code |
| 🔒 Report a vulnerability | **Not** an issue: see [SECURITY.md](SECURITY.md) |
| 🛠️ Send a fix | Fork → branch → PR. Small and focused beats big and sweeping |

## Set up

You need macOS on Apple silicon, a recent stable Rust, Node 18+ (for the tests and demo only) and `sqlite3`
(ships with macOS). Windows x64 builds too, with the MSVC build tools and CMake: `scripts\bundle-windows.ps1`.
Nobody has run that window on a real desktop yet, so reports from one are especially useful.

```bash
git clone https://github.com/TyronNA/devhub-app && cd devhub-app
cargo build                  # first build downloads CEF (~300 MB) into .cef/
node scripts/demo.js         # the UI with sample data and a fake claude — no account needed
DEBUG=1 scripts/bundle-macos.sh   # the native window needs the bundle: dist/Dev Hub.app
```

`target/debug/devhub` alone runs the server, not the window: Chromium loads from inside the `.app` bundle.

## Where things are

[README → Layout](README.md#layout) maps every file. The short version:

| Area | Files |
|---|---|
| State, sessions, queues, permissions | `src/hub.rs` (one actor owns everything) |
| HTTP, login, SSE, media | `src/server.rs` |
| Claude / Codex drivers | `src/claude/`, `src/codex/` |
| Native window + Chromium | `src/window.rs`, `src/chromium.rs` |
| The page (desktop and phone) | `web/chat.js`, `web/bridge.js`, `web/*.css` |
| README illustrations | `docs/cards/build.js` → `docs/images/` |

## Checks before a PR

```bash
cargo build && cargo test                     # unit tests in src/**
node tests/e2e/run.js target/debug/devhub     # real binary + fake claude/codex over HTTP
```

Both must pass; CI runs the same on macOS, and on Windows the unit tests plus `tests/e2e/smoke-windows.js`
against the bundled app. If you change the UI, attach a screenshot from
`node scripts/demo.js` (desktop width, and a phone viewport if the layout differs).

## Things that bite

- **`web/*` is compiled into the binary** (`include_str!`): a CSS/JS change needs a rebuild and an app
  restart, not a page reload.
- **`chat.js` runs on old iOS Safari.** No RegExp lookbehind, and build DOM with `createElement` —
  never `innerHTML`.
- **A Claude permission request must always get an answer** (deny on close or timeout). The CLI blocks
  until it does.
- **Don't edit `sessions.json` / `workspaces.json` while the app runs.** It holds them in memory and
  writes its copy back.
- **Much of the odd-looking code is there on purpose.** Comments explain the trap; read them (and
  `git log -p` on the lines) before "simplifying".
- The desktop side stays a native, bundled app. Proposals to run it in a browser tab or `--app` window
  will be declined.

## Style

- Match the surrounding code: dense, few blank lines, no reformatting of lines you didn't change.
- Comments explain the non-obvious *why* — a trap, a constraint, a contract. Existing comments are in
  Vietnamese; English is fine in new code.
- Commit subjects: a capitalised English sentence, no prefix — e.g. `Keep the queue when a turn is stopped`.

## License

Contributions are licensed under [MIT](LICENSE), like the rest of the project. No CLA.
