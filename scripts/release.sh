#!/bin/sh
# The installer, signed and notarized: builds Hitch.app, has Xcode sign it with the team's
# Developer ID and send it to Apple's notary service (through the account Xcode is signed in
# to, so no extra credentials), staples the ticket, and packs target/dist/Hitch-<version>.dmg.
# With --publish, uploads the DMG as GitHub release v<version>.
set -eu
cd "$(dirname "$0")/.."
team=${HITCH_TEAM:-GLLM38Y5T6}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
dist=target/dist
archive=$dist/Hitch.xcarchive
scripts/bundle.sh >/dev/null
rm -rf "$archive" "$dist/upload" "$dist/notarized"
mkdir -p "$archive/Products/Applications"
ditto target/release/Hitch.app "$archive/Products/Applications/Hitch.app"
cat > "$archive/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>ApplicationProperties</key><dict>
    <key>ApplicationPath</key><string>Applications/Hitch.app</string>
    <key>Architectures</key><array><string>arm64</string></array>
    <key>CFBundleIdentifier</key><string>dev.hitch.Hitch</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>Team</key><string>$team</string>
  </dict>
  <key>ArchiveVersion</key><integer>2</integer>
  <key>CreationDate</key><date>$(date -u +%Y-%m-%dT%H:%M:%SZ)</date>
  <key>Name</key><string>Hitch</string>
  <key>SchemeName</key><string>Hitch</string>
</dict></plist>
PLIST
cat > "$dist/export.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>method</key><string>developer-id</string>
  <key>teamID</key><string>$team</string>
  <key>signingStyle</key><string>automatic</string>
  <key>destination</key><string>upload</string>
</dict></plist>
PLIST
echo "signing and uploading for notarization..." >&2
xcodebuild -exportArchive -archivePath "$archive" -exportPath "$dist/upload" \
  -exportOptionsPlist "$dist/export.plist" -allowProvisioningUpdates -quiet >&2
echo "waiting for Apple's notary service..." >&2
i=0
until xcodebuild -exportNotarizedApp -archivePath "$archive" -exportPath "$dist/notarized" -quiet >/dev/null 2>&1; do
  i=$((i + 1))
  [ $i -lt 90 ] || { echo "notarization didn't finish in 30 minutes" >&2; exit 1; }
  sleep 20
done
app=$dist/notarized/Hitch.app
xcrun stapler validate -q "$app"
spctl -a -t exec "$app"
dmg=$(scripts/dmg.sh "$app")
echo "$dmg"
if [ "${1:-}" = "--publish" ]; then
  gh release create "v$version" "$dmg" --title "Hitch $version" --generate-notes
fi
