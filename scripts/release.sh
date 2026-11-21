#!/bin/sh
# Builds Hitch.app and its DMG (signed and notarized when the credentials are there; see
# README). With --publish, uploads the DMG as GitHub release v<version>.
set -eu
cd "$(dirname "$0")/.."
scripts/bundle.sh >/dev/null
dmg=$(scripts/dmg.sh)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
echo "$dmg"
if [ "${1:-}" = "--publish" ]; then
  xcrun stapler validate -q "$dmg" || { echo "refusing to publish a DMG that isn't notarized" >&2; exit 1; }
  gh release create "v$version" "$dmg" --title "Hitch $version" --generate-notes
fi
