#!/bin/sh
# Đóng gói `dist/Dev Hub.app` (+ zip) từ bản release. Chạy: scripts/bundle-macos.sh
#   DEBUG=1      đóng bản debug (nhanh, để thử cửa sổ — target/debug/devhub một mình không có Chromium)
#   INSTALL=1    chép vào ~/Applications (không cần sudo)
# Ký: SIGN_ID (hoặc SHA-1 trong ~/.config/devhub/sign-identity) nếu keychain có identity đó, không thì ad-hoc.
#   Ad-hoc đổi chữ ký mỗi lần build ⇒ macOS hỏi lại quyền thư mục; ký bằng chứng chỉ thì requirement cố định
#   (bundle id + CN) nên quyền giữ qua các lần build, tới khi chứng chỉ hết hạn. Notarize cần Developer ID.
set -eu
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP="dist/Dev Hub.app"
# Chromium (CEF) chỉ có bản arm64 trong .cef ⇒ không còn bản universal.
# Bản release đi lên GitHub: đường dẫn panic của crate (~/.cargo/registry/…) lộ tên user máy build ⇒ remap về ~.
# Dựng từ $HOME lúc chạy, không ghi vào .cargo/config.toml (chính dòng đó sẽ lộ tên trong repo public).
if [ "${DEBUG:-0}" = 1 ]; then cargo build --bins; OUT=target/debug
else RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~" cargo build --release --bins; OUT=target/release; fi
BIN=$OUT/devhub; ARCH=$(uname -m)
CEF_FW=$(ls -d .cef/*/cef_macos_*/"Chromium Embedded Framework.framework" | tail -1)
rm -rf "$APP"; mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Frameworks"
cp "$BIN" "$APP/Contents/MacOS/devhub"
# Framework CEF, bỏ ~220 bản dịch giao diện Chromium (51 MB) — trang của mình không dùng, giữ en + vi.
ditto "$CEF_FW" "$APP/Contents/Frameworks/Chromium Embedded Framework.framework"
find "$APP/Contents/Frameworks/Chromium Embedded Framework.framework/Resources" -name '*.lproj' -maxdepth 1 ! -name en.lproj ! -name vi.lproj -exec rm -rf {} +
# Helper: CEF tìm đúng tên "<tên executable> Helper (…).app" cạnh framework; cùng một bin devhub-helper.
# Không có Helper (Alerts): nó xin quyền thông báo macOS riêng, mà thông báo đã đi qua notify.rs của app.
for H in "" " (GPU)" " (Renderer)" " (Plugin)"; do
  HA="$APP/Contents/Frameworks/devhub Helper$H.app"; mkdir -p "$HA/Contents/MacOS"
  cp "$OUT/devhub-helper" "$HA/Contents/MacOS/devhub Helper$H"
  HID=io.github.tyronna.devhub.helper$(echo "$H" | tr -d ' ()' | tr 'A-Z' 'a-z' | sed 's/^./.&/')
  cat > "$HA/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>devhub Helper$H</string>
  <key>CFBundleIdentifier</key><string>$HID</string>
  <key>CFBundleExecutable</key><string>devhub Helper$H</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSUIElement</key><string>1</string>
  <key>LSEnvironment</key><dict><key>MallocNanoZone</key><string>0</string></dict>
</dict></plist>
PLIST
done
cp assets/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
# NSAllowsLocalNetworking: trang nạp từ http://127.0.0.1 — IP vốn được ATS miễn, khoá này để chắc.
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
if [ -n "$SIGN_ID" ] && security find-identity -v -p codesigning | grep -q "$SIGN_ID"; then ID=$SIGN_ID; SIGNED="cert $SIGN_ID"
else
  [ -n "$SIGN_ID" ] && echo "sign identity $SIGN_ID không có trong keychain — ký ad-hoc"
  ID=-; SIGNED=ad-hoc
fi
# Ký từ trong ra ngoài (không --deep): dylib + framework, từng helper, rồi app.
for L in "$APP/Contents/Frameworks/Chromium Embedded Framework.framework/Libraries/"*.dylib; do codesign --force --sign "$ID" "$L"; done
codesign --force --sign "$ID" "$APP/Contents/Frameworks/Chromium Embedded Framework.framework"
for HA in "$APP/Contents/Frameworks/"*Helper*.app; do codesign --force --sign "$ID" "$HA"; done
codesign --force --sign "$ID" "$APP"
codesign --verify --strict "$APP"
ZIP="dist/DevHub-$VERSION-macos-$ARCH.zip"
rm -f "$ZIP"; ditto -c -k --keepParent "$APP" "$ZIP"
if [ "${INSTALL:-0}" = 1 ]; then
  mkdir -p "$HOME/Applications"; rm -rf "$HOME/Applications/Dev Hub.app"; ditto "$APP" "$HOME/Applications/Dev Hub.app"
  echo "installed: $HOME/Applications/Dev Hub.app"
fi
echo "app: $APP ($(du -sh "$APP" | cut -f1)), zip: $ZIP ($(du -h "$ZIP" | cut -f1)), binary $(lipo -archs "$APP/Contents/MacOS/devhub"), signed: $SIGNED"
