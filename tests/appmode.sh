#!/bin/bash
# Backstage.app mode: the CLI inside the app hands commands to the app's daemon over exec.sock,
# which runs them as its own children; output, exit codes and the caller's session come back
# unchanged. Builds a throwaway Backstage.app (Tools/make-app.sh) and runs it in a temporary home.
# Needs no permissions: only commands that don't touch apps.
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d /tmp/backstage-appmode.XXXX)"
export BACKSTAGE_HOME="$WORK/home"
mkdir -p "$BACKSTAGE_HOME"
failures=0
ok() { echo "  ok   $1"; }
fail() { echo "  FAIL $1"; failures=$((failures + 1)); }
check() { if eval "$2"; then ok "$1"; else fail "$1"; fi; }

echo "== build the app"
"$ROOT/Tools/make-app.sh" "$WORK/app" > "$WORK/make-app.log" 2>&1 || { cat "$WORK/make-app.log"; exit 1; }
ln -s "$WORK/app/Backstage.app/Contents/MacOS/backstage" "$WORK/backstage"
bin="$WORK/backstage"
cleanup() { "$bin" stop --all > /dev/null 2>&1; echo "artifacts: $WORK"; }
trap cleanup EXIT

echo "== the daemon is the app"
"$bin" start > "$WORK/start.json" 2>&1
pid="$(jq -r '.pid // empty' "$WORK/start.json")"
check "start reports a daemon" '[[ -n "$pid" ]]'
check "the daemon runs the app's binary" 'ps -o command= -p "$pid" | grep -q "Backstage.app/Contents/MacOS/backstage __daemon"'
check "its parent is launchd (opened by LaunchServices)" '[[ "$(ps -o ppid= -p "$pid" | tr -d " ")" == 1 ]]'
for _ in $(seq 1 50); do [[ -S "$BACKSTAGE_HOME/exec.sock" ]] && break; sleep 0.1; done
check "exec.sock exists, this user only" '[[ -S "$BACKSTAGE_HOME/exec.sock" && "$(stat -f %Lp "$BACKSTAGE_HOME/exec.sock")" == ?00 ]]'

echo "== commands run in the app"
before="$(grep -c "command: list" "$BACKSTAGE_HOME/daemon.log")"
"$bin" list > "$WORK/list.json"; rc=$?
check "list succeeds" '[[ $rc == 0 ]] && jq -e ".apps" "$WORK/list.json" > /dev/null'
check "the daemon ran it" '[[ "$(grep -c "command: list" "$BACKSTAGE_HOME/daemon.log")" -gt $before ]]'
local_session="$(BACKSTAGE_LOCAL=1 "$bin" list | jq -r .session)"
check "the caller's session comes through" '[[ "$(jq -r .session "$WORK/list.json")" == "$local_session" && -n "$local_session" ]]'
check "an explicit session comes through" '[[ "$(BACKSTAGE_SESSION=appmode-test "$bin" list | jq -r .session)" == appmode-test ]]'
after="$(grep -c "command: list" "$BACKSTAGE_HOME/daemon.log")"
BACKSTAGE_LOCAL=1 "$bin" list > /dev/null
check "BACKSTAGE_LOCAL=1 runs it here" '[[ "$(grep -c "command: list" "$BACKSTAGE_HOME/daemon.log")" == "$after" ]]'

echo "== output and exit codes"
"$bin" quit --pid 999999 > "$WORK/q-proxy.json" 2> "$WORK/q-proxy.err"; rc_proxy=$?
BACKSTAGE_LOCAL=1 "$bin" quit --pid 999999 > "$WORK/q-local.json" 2> "$WORK/q-local.err"; rc_local=$?
check "a failing command's exit code comes back ($rc_proxy)" '[[ $rc_proxy != 0 && $rc_proxy == $rc_local ]]'
check "and its output, identical to running it here" 'diff -q "$WORK/q-proxy.json" "$WORK/q-local.json" > /dev/null'
check "and its error output" 'diff -q "$WORK/q-proxy.err" "$WORK/q-local.err" > /dev/null'
(cd "$WORK" && "$bin" launch ./no-such.app > "$WORK/cwd.json" 2>&1)
check "relative paths resolve in the caller's directory" 'grep -q "$WORK/no-such.app\|no-such.app" "$WORK/cwd.json" && ! grep -q "$HOME/no-such.app" "$WORK/cwd.json"'

echo "== stop"
"$bin" stop --all > /dev/null 2>&1
for _ in $(seq 1 50); do kill -0 "$pid" 2> /dev/null || break; sleep 0.1; done
check "the daemon exits" '! kill -0 "$pid" 2> /dev/null'
check "exec.sock is removed" '[[ ! -e "$BACKSTAGE_HOME/exec.sock" ]]'

if (( failures )); then echo "APP MODE TESTS FAILED ($failures)"; exit 1; fi
echo "APP MODE TESTS PASSED"
