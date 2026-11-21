#!/bin/sh
# Builds the installer: target/dist/Hitch-<version>.dmg, the app beside an Applications link,
# with the Paper Knot as the volume icon. Run scripts/bundle.sh first (or pass --build).
set -eu
cd "$(dirname "$0")/.."
if [ "${1:-}" = "--build" ]; then scripts/bundle.sh >/dev/null; fi
app=target/release/Hitch.app
[ -d "$app" ] || { echo "no $app; run scripts/bundle.sh" >&2; exit 1; }
version=$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$app/Contents/Info.plist")
out=target/dist/Hitch-$version.dmg
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p target/dist "$stage/Hitch"
ditto "$app" "$stage/Hitch/Hitch.app"
ln -s /Applications "$stage/Hitch/Applications"
cp styles/Hitch-Paper-Knot.icns "$stage/Hitch/.VolumeIcon.icns"
SetFile -a C "$stage/Hitch" 2>/dev/null || true
# Read-write first so the volume-icon flag sticks, then compress.
hdiutil create -quiet -fs HFS+ -volname Hitch -srcfolder "$stage/Hitch" -format UDRW -ov "$stage/rw.dmg"
mkdir "$stage/mnt"
hdiutil attach -quiet -nobrowse -noautoopen -mountpoint "$stage/mnt" "$stage/rw.dmg"
SetFile -a C "$stage/mnt" 2>/dev/null || true
hdiutil detach -quiet "$stage/mnt"
rm -f "$out"
hdiutil convert -quiet "$stage/rw.dmg" -format UDZO -imagekey zlib-level=9 -o "$out"
# Signed like the app, then notarized and stapled when `hitch-notary` credentials are stored
# (xcrun notarytool store-credentials hitch-notary ...).
sign=$(codesign -dv "$app" 2>&1 | sed -n 's/^Authority=\(Developer ID Application: .*\)/\1/p' | head -1)
if [ -n "$sign" ]; then
  codesign --sign "$sign" --timestamp "$out"
  if xcrun notarytool history --keychain-profile hitch-notary >/dev/null 2>&1; then
    xcrun notarytool submit "$out" --keychain-profile hitch-notary --wait >&2
    xcrun stapler staple "$out" >&2
    spctl -a -t open --context context:primary-signature -v "$out" >&2
  else
    echo "note: no hitch-notary credentials; the DMG is signed but not notarized" >&2
  fi
fi
echo "$out"
