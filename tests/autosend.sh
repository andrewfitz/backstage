#!/bin/bash
# Auto-send, relaunching hidden: an app opened normally (as Finder opens it: a document, arguments,
# an environment variable) is quit and launched again backstage in the user's session, with all
# of that passed on, and without a Dock tile. Then the as-is mode: the running app is sent.
# Nothing shows on the user's screen: the probe is opened hidden and in the background.
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
bin="${BACKSTAGE_BIN:-$ROOT/.build/release/backstage}"
WORK="$(cd "$(mktemp -d /tmp/backstage-autosend.XXXX)" && pwd -P)"
export BACKSTAGE_HOME="$WORK/home"
mkdir -p "$BACKSTAGE_HOME"
failures=0
ok() { echo "  ok   $1"; }
fail() { echo "  FAIL $1"; failures=$((failures + 1)); }
check() { if eval "$2"; then ok "$1"; else fail "$1"; fi; }
cleanup() { "$bin" stop --all > /dev/null 2>&1; pkill -f "$WORK/AutoSendProbe.app" 2> /dev/null; echo "artifacts: $WORK"; }
trap cleanup EXIT

echo "== build the probe"
APP="$WORK/AutoSendProbe.app"
mkdir -p "$APP/Contents/MacOS"
swiftc -O -o "$APP/Contents/MacOS/AutoSendProbe" "$ROOT/tests/autosendprobe.swift" 2> "$WORK/build.log" || { cat "$WORK/build.log"; exit 1; }
swiftc -O -o "$WORK/autosend-open" "$ROOT/tests/autosend-open.swift" 2>> "$WORK/build.log" || { cat "$WORK/build.log"; exit 1; }
BID="dev.backstage.test.autosendprobe.$$"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key><string>AutoSendProbe</string>
  <key>CFBundleIdentifier</key><string>$BID</string>
  <key>CFBundleName</key><string>AutoSendProbe</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>NSPrincipalClass</key><string>NSApplication</string>
  <key>CFBundleDocumentTypes</key><array><dict>
    <key>CFBundleTypeRole</key><string>Viewer</string>
    <key>LSItemContentTypes</key><array><string>public.plain-text</string></array>
  </dict></array>
</dict></plist>
PLIST
codesign --force --sign - "$APP" 2>/dev/null
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP"
DOC="$WORK/notes for the probe.txt"
echo "hello" > "$DOC"
LOG="$WORK/probe.log"

echo "== relaunch hidden (the default)"
"$bin" start > /dev/null || { echo "daemon didn't start"; exit 1; }
"$bin" settings auto-send add "$APP" | jq -e '[.autoSend[] | select(.relaunch == true)] | length == 1' > /dev/null \
    && ok "rule added, relaunching hidden" || fail "rule add"
sleep 1
first="$("$WORK/autosend-open" "$APP" "$DOC" "$LOG")"
check "the probe opened (pid $first)" '[[ -n "$first" && "$first" -gt 0 ]]'
for _ in $(seq 1 150); do grep -q "relaunched AutoSendProbe hidden\|couldn't relaunch AutoSendProbe" "$BACKSTAGE_HOME/daemon.log" && break; sleep 0.1; done
grep "auto-send" "$BACKSTAGE_HOME/daemon.log" | sed 's/^/       /'
check "the daemon relaunched it" 'grep -q "relaunched AutoSendProbe hidden" "$BACKSTAGE_HOME/daemon.log"'
check "the original quit" '! kill -0 "$first" 2> /dev/null'
second="$("$bin" list --all | jq -r --arg b "$BID" '[.apps[] | select(.bundleID == $b or (.name // "" | test("AutoSendProbe")))][0].pid // empty')"
check "the new copy is the user's, backstage (pid ${second:-none})" '[[ -n "$second" && "$second" != "$first" ]] && "$bin" list --all | jq -e --argjson p "${second:-0}" "[.apps[] | select(.pid == \$p and .session == \"user\")] | length == 1" > /dev/null'
sleep 1.5
check "it opened the same document" 'jq -s -e --argjson p "${second:-0}" --arg d "$DOC" "[.[] | select(.pid == \$p and .event == \"open\" and .path == \$d)] | length == 1" "$LOG" > /dev/null'
check "with the same arguments" 'jq -s -e --argjson p "${second:-0}" "[.[] | select(.pid == \$p and .event == \"launched\" and (.arguments | index(\"-probeFlag\")) and (.arguments | index(\"value with spaces\")))] | length == 1" "$LOG" > /dev/null'
check "and environment" 'jq -s -e --argjson p "${second:-0}" "[.[] | select(.pid == \$p and .event == \"launched\" and .probeVar == \"42\")] | length == 1" "$LOG" > /dev/null'
check "and no Dock tile" 'jq -s -e --argjson p "${second:-0}" "[.[] | select(.pid == \$p and .event == \"policy\" and .policy != \"regular\")] | length == 1" "$LOG" > /dev/null'
check "it's on the hidden display" '"$bin" list --all | jq -e --argjson p "${second:-0}" "[.apps[] | select(.pid == \$p) | .windows[]?] | length >= 1" > /dev/null'
"$bin" quit --pid "$second" > /dev/null 2>&1

echo "== as is"
"$bin" settings auto-send add "$APP" --as-is | jq -e '[.autoSend[] | select(.relaunch == false)] | length == 1' > /dev/null \
    && ok "rule changed to as is" || fail "rule --as-is"
sleep 1
third="$("$WORK/autosend-open" "$APP" "$DOC" "$LOG")"
for _ in $(seq 1 100); do grep -q "sent pid $third " "$BACKSTAGE_HOME/daemon.log" && break; sleep 0.1; done
check "the running app was sent, not relaunched" 'grep -q "sent pid $third " "$BACKSTAGE_HOME/daemon.log" && kill -0 "$third"'

if (( failures )); then echo "AUTO-SEND TESTS FAILED ($failures)"; exit 1; fi
echo "AUTO-SEND TESTS PASSED"
