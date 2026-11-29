#!/bin/bash
# Builds the distributable Backstage.app: release build, app bundle (hardened runtime), Developer ID
# signing and notarization through the Xcode account (Tools/notarize.sh), a DMG, and the Sparkle
# appcast signed with Backstage's key from the login keychain (account "backstage").
#   Tools/release-app.sh            -> dist/Backstage-<version>.dmg, dist/appcast.xml
# NOTARIZE_TEAM defaults to 44XS8S26W2. SKIP_NOTARIZE=1 builds an unnotarized DMG (testing only).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TEAM="${NOTARIZE_TEAM:-44XS8S26W2}"
VERSION="$(sed -n 's/^let backstageVersion = "\(.*\)"/\1/p' "$ROOT/Sources/backstage/Version.swift")"
DIST="$ROOT/dist"
cd "$ROOT"
make build
"$ROOT/Tools/make-app.sh" "$DIST"
APP="$DIST/Backstage.app"
if [[ "${SKIP_NOTARIZE:-}" != 1 ]]; then
    "$ROOT/Tools/notarize.sh" "$APP" "$TEAM"
fi
codesign --verify --deep --strict "$APP"
codesign -dv "$APP" 2>&1 | grep -E "Authority=|TeamIdentifier" | head -3

# DMG: the app and a link to /Applications.
VOLUME="$(mktemp -d "${TMPDIR:-/tmp}/backstage-dmg.XXXXXX")"
trap 'rm -rf "$VOLUME"' EXIT
ditto "$APP" "$VOLUME/Backstage.app"
ln -s /Applications "$VOLUME/Applications"
DMG="$DIST/Backstage-$VERSION.dmg"
rm -f "$DMG"
hdiutil create -volname "Backstage" -srcfolder "$VOLUME" -ov -format UDZO "$DMG" > /dev/null
echo "$DMG"

# Appcast: generate_appcast signs the DMG with the key in the keychain and writes appcast.xml for
# every archive in its folder; only this release's DMG goes in.
SPARKLE="$("$ROOT/Tools/fetch-sparkle.sh")"
FEED="$(mktemp -d "${TMPDIR:-/tmp}/backstage-appcast.XXXXXX")"
cp "$DMG" "$FEED/"
"$SPARKLE/bin/generate_appcast" --account backstage \
    --download-url-prefix "https://github.com/andrewfitz/backstage/releases/download/v$VERSION/" \
    --link "https://github.com/andrewfitz/backstage" "$FEED"
cp "$FEED/appcast.xml" "$DIST/appcast.xml"
rm -rf "$FEED"
echo "$DIST/appcast.xml"
