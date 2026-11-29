#!/bin/bash
# Re-sign a built Backstage.app with the team's cloud-managed Developer ID certificate
# through the Xcode account (no local certificate needed), notarize it, and replace it
# with the stapled copy. The app must already be signed with the hardened runtime.
#   Tools/notarize.sh path/to/Backstage.app TEAM_ID
set -euo pipefail

if [[ $# -ne 2 || -z "${2:-}" || ! -d "${1:-}/Contents" ]]; then
    echo "usage: $0 path/to/Backstage.app TEAM_ID" >&2
    exit 2
fi
APP="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
TEAM="$2"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/backstage-notarize.XXXXXX")"
REPLACEMENT=""
cleanup() {
    if [[ -n "$REPLACEMENT" ]]; then rm -rf "$REPLACEMENT"; fi
    rm -rf "$WORK"
}
trap cleanup EXIT
ARCHIVE="$WORK/Backstage.xcarchive"

# xcodebuild only distributes archives, so wrap the SwiftPM-built app in a minimal one.
mkdir -p "$ARCHIVE/Products/Applications"
ditto "$APP" "$ARCHIVE/Products/Applications/Backstage.app"
python3 - "$ARCHIVE" "$TEAM" "$WORK/export.plist" <<'PY'
import datetime, plistlib, sys
archive, team, export = sys.argv[1:]
with open(f"{archive}/Products/Applications/Backstage.app/Contents/Info.plist", "rb") as f:
    info = plistlib.load(f)
with open(f"{archive}/Info.plist", "wb") as f:
    plistlib.dump({
        "ApplicationProperties": {
            "ApplicationPath": "Applications/Backstage.app",
            "CFBundleIdentifier": info["CFBundleIdentifier"],
            "CFBundleShortVersionString": info["CFBundleShortVersionString"],
            "CFBundleVersion": info["CFBundleVersion"],
            "Team": team,
        },
        "ArchiveVersion": 2,
        "CreationDate": datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None),
        "Name": "Backstage",
        "SchemeName": "Backstage",
    }, f)
with open(export, "wb") as f:
    plistlib.dump({"method": "developer-id", "signingStyle": "automatic",
                   "teamID": team, "destination": "upload"}, f)
PY

echo "Uploading Backstage for notarization (team $TEAM)…"
xcodebuild -exportArchive -archivePath "$ARCHIVE" -exportPath "$WORK/upload" \
    -exportOptionsPlist "$WORK/export.plist" -allowProvisioningUpdates >"$WORK/upload.log" 2>&1 \
    || { cat "$WORK/upload.log" >&2; exit 1; }

# The upload returns before Apple's verdict; the stapled export succeeds once accepted.
START=$SECONDS
while true; do
    if xcodebuild -exportNotarizedApp -archivePath "$ARCHIVE" \
        -exportPath "$WORK/notarized" >"$WORK/notary.log" 2>&1; then
        break
    fi
    if ! grep -q "processing and not ready" "$WORK/notary.log"; then
        cat "$WORK/notary.log" >&2
        echo "error: notarization failed; see the Xcode Organizer for Apple's log." >&2
        exit 1
    fi
    REMAINING=$((14400 - (SECONDS - START)))
    if (( REMAINING <= 0 )); then
        cat "$WORK/notary.log" >&2
        echo "error: notarization did not finish within four hours." >&2
        exit 1
    fi
    sleep "$((REMAINING < 15 ? REMAINING : 15))"
done

NOTARIZED="$WORK/notarized/Backstage.app"
xcrun stapler validate "$NOTARIZED"
spctl --assess --type execute "$NOTARIZED"
# Stage the verified app on the destination volume and atomically exchange paths.
REPLACEMENT="$(mktemp -d "$(dirname "$APP")/.backstage-notarized.XXXXXX")"
ditto "$NOTARIZED" "$REPLACEMENT/Backstage.app"
python3 - "$REPLACEMENT/Backstage.app" "$APP" <<'PY'
import ctypes, os, sys

rename = ctypes.CDLL(None, use_errno=True).renamex_np
rename.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint)
rename.restype = ctypes.c_int
RENAME_SWAP = 0x00000002
if rename(os.fsencode(sys.argv[1]), os.fsencode(sys.argv[2]), RENAME_SWAP) != 0:
    error = ctypes.get_errno()
    raise OSError(error, os.strerror(error), sys.argv[2])
PY
echo "Notarized and stapled: $APP"
