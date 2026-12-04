#!/bin/sh
# Dev Hub tự chạy khi đăng nhập và tự mở lại khi crash (thoát mã ≠ 0). ⌘Q là thoát mã 0 ⇒ launchd để yên.
#   scripts/launch-agent.sh install     # ghi plist + nạp (app đang chạy sẵn thì bản launchd chỉ đưa cửa sổ lên rồi thoát)
#   scripts/launch-agent.sh uninstall
# Máy bật FileVault: sau khi khởi động lại vẫn phải đăng nhập tại máy một lần — trước đó không có phiên Aqua nào để chạy.
set -eu
LABEL=local.devhub.app
PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
BIN="$HOME/Applications/Dev Hub.app/Contents/MacOS/devhub"
DOMAIN="gui/$(id -u)"

case "${1:-}" in
install)
  [ -x "$BIN" ] || { echo "chưa có $BIN — chạy INSTALL=1 scripts/bundle-macos.sh trước"; exit 1; }
  mkdir -p "$HOME/Library/LaunchAgents"
  cat > "$PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key><array><string>$BIN</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>ProcessType</key><string>Interactive</string>
</dict></plist>
EOF
  launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
  launchctl bootstrap "$DOMAIN" "$PLIST"
  echo "installed: $PLIST"
  ;;
uninstall)
  launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
  rm -f "$PLIST"
  echo "removed: $PLIST"
  ;;
*) echo "usage: $0 install|uninstall"; exit 2 ;;
esac
