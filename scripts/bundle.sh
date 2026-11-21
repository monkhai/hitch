#!/bin/sh
# Builds Hitch.app (release) with the Paper Knot icon: target/release/Hitch.app
# Signed ad hoc with hardened runtime; scripts/release.sh re-signs it with Developer ID.
set -eu
cd "$(dirname "$0")/.."
cargo build -p hitch --release ${CARGO_JOBS:+-j "$CARGO_JOBS"}
app=target/release/Hitch.app
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/hitch "$app/Contents/MacOS/Hitch"
cp styles/Hitch-Paper-Knot.icns "$app/Contents/Resources/Hitch.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Hitch</string>
  <key>CFBundleDisplayName</key><string>Hitch</string>
  <key>CFBundleIdentifier</key><string>dev.hitch.Hitch</string>
  <key>CFBundleExecutable</key><string>Hitch</string>
  <key>CFBundleIconFile</key><string>Hitch</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHumanReadableCopyright</key><string>MIT licensed</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
PLIST
codesign --force --options runtime --sign - "$app" 2>/dev/null
echo "$app"
