#!/bin/sh
# Packs an app into the installer: target/dist/Hitch-<version>.dmg, the app beside an
# Applications link, with the Paper Knot as the volume icon. Signed with Developer ID when the
# keychain has it.  usage: scripts/dmg.sh [path/to/Hitch.app]
set -eu
cd "$(dirname "$0")/.."
app=${1:-target/release/Hitch.app}
[ -d "$app" ] || { echo "no $app; run scripts/bundle.sh" >&2; exit 1; }
version=$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$app/Contents/Info.plist")
out=target/dist/Hitch-$version.dmg
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p target/dist "$stage/Hitch" "$stage/mnt"
ditto "$app" "$stage/Hitch/Hitch.app"
ln -s /Applications "$stage/Hitch/Applications"
cp styles/Hitch-Paper-Knot.icns "$stage/Hitch/.VolumeIcon.icns"
# Read-write first so the volume-icon flag sticks, then compress.
hdiutil create -quiet -fs HFS+ -volname Hitch -srcfolder "$stage/Hitch" -format UDRW -ov "$stage/rw.dmg"
hdiutil attach -quiet -nobrowse -noautoopen -mountpoint "$stage/mnt" "$stage/rw.dmg"
SetFile -a C "$stage/mnt" 2>/dev/null || true
hdiutil detach -quiet "$stage/mnt"
rm -f "$out"
hdiutil convert -quiet "$stage/rw.dmg" -format UDZO -imagekey zlib-level=9 -o "$out"
id=$(security find-identity -v -p codesigning | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p' | head -1)
if [ -n "$id" ]; then codesign --sign "$id" --timestamp "$out"; fi
echo "$out"
