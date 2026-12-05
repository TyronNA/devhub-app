#!/bin/sh
# Đóng gói `dist/Dev Hub.app` (+ zip) từ bản release. Chạy: scripts/bundle-macos.sh
#   UNIVERSAL=1  thêm x86_64 và gộp bằng lipo (cần `rustup target add x86_64-apple-darwin`)
#   INSTALL=1    chép vào ~/Applications (không cần sudo)
# Ký: SIGN_ID (hoặc SHA-1 trong ~/.config/devhub/sign-identity) nếu keychain có identity đó, không thì ad-hoc.
#   Ad-hoc đổi chữ ký mỗi lần build ⇒ macOS hỏi lại quyền thư mục; ký bằng chứng chỉ thì requirement cố định
#   (bundle id + CN) nên quyền giữ qua các lần build, tới khi chứng chỉ hết hạn. Notarize cần Developer ID.
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP="dist/Dev Hub.app"
if [ "${UNIVERSAL:-0}" = 1 ]; then
  cargo build --release --target aarch64-apple-darwin --target x86_64-apple-darwin
  mkdir -p target/universal
  lipo -create -output target/universal/devhub target/aarch64-apple-darwin/release/devhub target/x86_64-apple-darwin/release/devhub
  BIN=target/universal/devhub; ARCH=universal
else
  cargo build --release
  BIN=target/release/devhub; ARCH=$(uname -m)
fi
rm -rf "$APP"; mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/devhub"
cp assets/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
# NSAllowsLocalNetworking: WebView nạp http://127.0.0.1 — IP vốn được ATS miễn, khoá này để chắc.
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Dev Hub</string>
  <key>CFBundleDisplayName</key><string>Dev Hub</string>
  <key>CFBundleIdentifier</key><string>io.github.tyronna.devhub</string>
  <key>CFBundleExecutable</key><string>devhub</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSDocumentsFolderUsageDescription</key><string>Agents and projects you registered live here; Dev Hub runs their CLIs, git and bot status commands.</string>
  <key>NSDesktopFolderUsageDescription</key><string>Agents and projects you registered live here; Dev Hub runs their CLIs, git and bot status commands.</string>
  <key>NSDownloadsFolderUsageDescription</key><string>Agents and projects you registered live here; Dev Hub runs their CLIs, git and bot status commands.</string>
  <key>NSAppTransportSecurity</key><dict><key>NSAllowsLocalNetworking</key><true/></dict>
</dict></plist>
PLIST
plutil -lint "$APP/Contents/Info.plist" >/dev/null
SIGN_ID=${SIGN_ID:-$(cat "$HOME/.config/devhub/sign-identity" 2>/dev/null || true)}
if [ -n "$SIGN_ID" ] && security find-identity -v -p codesigning | grep -q "$SIGN_ID"; then
  codesign --force --sign "$SIGN_ID" "$APP"; SIGNED="cert $SIGN_ID"
else
  [ -n "$SIGN_ID" ] && echo "sign identity $SIGN_ID không có trong keychain — ký ad-hoc"
  codesign --force --sign - "$APP"; SIGNED=ad-hoc
fi
codesign --verify --strict "$APP"
ZIP="dist/DevHub-$VERSION-macos-$ARCH.zip"
rm -f "$ZIP"; ditto -c -k --keepParent "$APP" "$ZIP"
if [ "${INSTALL:-0}" = 1 ]; then
  mkdir -p "$HOME/Applications"; rm -rf "$HOME/Applications/Dev Hub.app"; ditto "$APP" "$HOME/Applications/Dev Hub.app"
  echo "installed: $HOME/Applications/Dev Hub.app"
fi
echo "app: $APP ($(du -sh "$APP" | cut -f1)), zip: $ZIP ($(du -h "$ZIP" | cut -f1)), binary $(lipo -archs "$APP/Contents/MacOS/devhub"), signed: $SIGNED"
