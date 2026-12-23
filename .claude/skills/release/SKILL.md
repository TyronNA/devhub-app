---
name: release
description: Ship the Dev Hub Rust app — test, commit, push, build the release bundle and install into ~/Applications. Use when the user says "release", "ship it", "deploy", "build app", "cài lại app", "commit push deploy" in devhub-app.
---

# release — Dev Hub app

1. `git status --short && git log --oneline -3` — stage only files you touched, by name.
2. `cargo test`, then `cargo build && node tests/e2e/run.js target/debug/devhub`. Report counts; real output on failure.
3. Commit (capitalised sentence + attribution trailer); `git push origin main` only when asked.
4. `~/.claude/bin/heavy -w 4 zsh -c 'cd ~/Projects/devhub-app && INSTALL=1 scripts/bundle-macos.sh'`
   (LTO fat ≈ 40 s). Check: `strings "$HOME/Applications/Dev Hub.app/Contents/MacOS/devhub" | grep -c '<new string>'` ≥ 1.
5. Restart (automatic, owner's choice): `scripts/restart-app.sh` — detaches first (ppid 1, so quitting the app
   does not kill it), waits 5 s so this chat's last reply gets through, sends SIGTERM (graceful: store written,
   CLIs closed), relaunches via the LaunchAgent if loaded, else `open`. 🔴 Run it as the LAST tool call, after
   everything else is verified — when this chat is a child of Dev Hub the session ends with the app.
   Result: `$TMPDIR/devhub-restart.log`. Phone CSS/JS still needs the Home Screen PWA closed and reopened.
   The bundle line ends `signed: cert …`; `signed: ad-hoc` means the identity in
   `~/.config/devhub/sign-identity` is missing from the keychain ⇒ macOS re-asks for folder access.
6. Nothing goes to n100 or the old VS Code extension.

## GitHub release (only when asked), between steps 4 and 5

1. Bump `version` in `Cargo.toml` (`cargo build` updates `Cargo.lock`), commit, push, wait for CI to pass on that commit.
2. macOS zip: step 4 wrote it, `dist/DevHub-<v>-macos-arm64.zip`. Keep the certificate signature (`signed: cert …`):
   ad-hoc would make macOS ask every user for folder access again. Rebuild if the bump came after step 4.
3. Windows zip: the `DevHub-windows-x64` artifact of that same CI run (`gh run download`); it cannot be built on the Mac.
4. `gh release create v<v> --prerelease` with both zips, notes per platform and SHA-256. `gh` needs the TyronNA token:
   `env -u GITHUB_TOKEN GH_TOKEN="$(env -u GITHUB_TOKEN gh auth token -u TyronNA)" gh …`.
