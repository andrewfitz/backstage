#!/bin/bash
# Assembles Backstage.app from a release build: the backstage binary (CLI and daemon in one), the
# injected library under Frameworks, and the icon. Signs it with the hardened runtime.
#   Tools/make-app.sh [OUT_DIR]         (default: dist)
#   SIGN_IDENTITY="Developer ID Application: …" Tools/make-app.sh
# Without SIGN_IDENTITY it uses an "Apple Development" identity from the keychain if there is one
# (so macOS keeps the app's permission grants across rebuilds), else signs ad hoc.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:-$ROOT/dist}"
BIN_DIR="$(cd "$ROOT" && swift build -c release --show-bin-path)"
VERSION="$(sed -n 's/^let backstageVersion = "\(.*\)"/\1/p' "$ROOT/Sources/backstage/Version.swift")"
BUILD="${BUILD_NUMBER:-$(cd "$ROOT" && git rev-list --count HEAD 2>/dev/null || echo 1)}"
APP="$OUT/Backstage.app"
STAGE="$(mktemp -d "${TMPDIR:-/tmp}/backstage-app.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT

mkdir -p "$STAGE/Backstage.app/Contents/MacOS" "$STAGE/Backstage.app/Contents/Frameworks" "$STAGE/Backstage.app/Contents/Resources"
cp "$BIN_DIR/backstage" "$STAGE/Backstage.app/Contents/MacOS/backstage"
cp "$BIN_DIR/libbackstage-inaudible.dylib" "$STAGE/Backstage.app/Contents/Frameworks/libbackstage-inaudible.dylib"
SPARKLE="$("$ROOT/Tools/fetch-sparkle.sh")"
ditto "$SPARKLE/Sparkle.framework" "$STAGE/Backstage.app/Contents/Frameworks/Sparkle.framework"
if [[ -f "$ROOT/Resources/AppIcon.icns" ]]; then cp "$ROOT/Resources/AppIcon.icns" "$STAGE/Backstage.app/Contents/Resources/AppIcon.icns"; fi
cat > "$STAGE/Backstage.app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>backstage</string>
    <key>CFBundleIdentifier</key><string>dev.backstage.app</string>
    <key>CFBundleName</key><string>Backstage</string>
    <key>CFBundleDisplayName</key><string>Backstage</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$BUILD</string>
    <key>CFBundleIconFile</key><string>AppIcon</string>
    <key>LSMinimumSystemVersion</key><string>14.2</string>
    <key>LSUIElement</key><true/>
    <key>NSHighResolutionCapable</key><true/>
    <key>SUFeedURL</key><string>https://github.com/andrewfitz/backstage/releases/latest/download/appcast.xml</string>
    <key>SUPublicEDKey</key><string>M6H8UnsFuA2QbnPKu5hhVGXPiNar92Ieend7MVxtuXQ=</string>
    <key>SUEnableAutomaticChecks</key><true/>
    <key>NSHumanReadableCopyright</key><string>A hidden display for your Mac: agents test apps there, and you send apps there.</string>
</dict>
</plist>
PLIST

IDENTITY="${SIGN_IDENTITY:-}"
if [[ -z "$IDENTITY" ]]; then
    IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*\([0-9A-F]\{40\}\) "Apple Development: .*/\1/p' | head -1)"
    IDENTITY="${IDENTITY:--}"
fi
# Inside out: Sparkle's helpers and framework, the library, then the app (the binary is its main
# executable).
FW="$STAGE/Backstage.app/Contents/Frameworks"
SIGN=(codesign --force --options runtime --timestamp=none --sign "$IDENTITY")
for xpc in "$FW"/Sparkle.framework/Versions/B/XPCServices/*.xpc; do "${SIGN[@]}" "$xpc"; done
"${SIGN[@]}" "$FW/Sparkle.framework/Versions/B/Autoupdate"
"${SIGN[@]}" "$FW/Sparkle.framework/Versions/B/Updater.app"
"${SIGN[@]}" "$FW/Sparkle.framework"
"${SIGN[@]}" "$FW/libbackstage-inaudible.dylib"
codesign --force --options runtime --timestamp=none --sign "$IDENTITY" "$STAGE/Backstage.app"
codesign --verify --deep --strict "$STAGE/Backstage.app"

mkdir -p "$OUT"
if [[ -d "$APP" ]]; then mv "$APP" "$STAGE/old.app"; fi
mv "$STAGE/Backstage.app" "$APP"
echo "$APP ($VERSION, build $BUILD, signed with ${IDENTITY:0:12})"
