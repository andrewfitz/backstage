"""Phase 6 two-session load and soak against the Win32 fixture."""

import json
import re
import struct
import time
from concurrent.futures import FIRST_EXCEPTION, ThreadPoolExecutor, wait
from pathlib import Path
from threading import Barrier

from lifecycle import process_exit_probe
from support import Suite, SuiteSkip, require


SESSIONS = ("a", "b")
COMMAND_TIMEOUT = 20
RESTART_CYCLES = 3
STOP_BUSY = "another Backstage command is still running"
COUNTER = re.compile(r"Counter: ([0-9]+)")


def _concurrent(pool, *calls):
    # Release all callers together, including two independent clients when a
    # round contends on one target. A failed submission must release waiters.
    start = Barrier(len(calls), timeout=COMMAND_TIMEOUT)
    futures = []

    def invoke(call):
        start.wait()
        return call()

    try:
        for call in calls:
            futures.append(pool.submit(invoke, call))
        done, _ = wait(futures, return_when=FIRST_EXCEPTION)
        for future in futures:
            if future in done:
                future.result()
        return [future.result() for future in futures]
    except BaseException:
        start.abort()
        for future in futures:
            future.cancel()
        # The executor context joins in-flight calls before runner teardown.
        raise


def _inventory(suite, session, session_id, expected, *, all_sessions=False):
    args = ("list", "--all") if all_sessions else ("list",)
    data = suite.json(*args, session=session, timeout=COMMAND_TIMEOUT)
    actual = sorted((app["pid"], app["session"]) for app in data["apps"])
    require(data["session"] == session_id and actual == sorted(expected),
            f"{session} {args}: expected {expected!r}, got {data!r}")


def _find(suite, session, pid, *selector, default=False):
    target = () if default else ("--pid", str(pid))
    result = suite.json("find", *target, *selector, session=session, timeout=5)
    require(result["pid"] == pid, f"{session} find {selector!r} resolved to {result['pid']}, expected {pid}")
    return result["elements"]


def _ref(suite, session, pid, *selector):
    elements = _find(suite, session, pid, *selector, default=True)
    require(len(elements) == 1, f"{session} expected one match for {selector!r}, got {elements!r}")
    return elements[0]["ref"]


def _input(suite, session, pid, verb, *args):
    result = suite.json(verb, *args, "--pid", str(pid), session=session, timeout=COMMAND_TIMEOUT)
    require(result.get("ok") is True, f"{session} {verb} failed: {result!r}")


def _type(suite, session, pid, marker):
    field = _ref(suite, session, pid, "--role", "edit", "--text", "Text")
    if suite.mode == "display":
        _input(suite, session, pid, "set", field, "")
    # Display typing uses the focused control in the selected process.
    _input(suite, session, pid, "focus", field)
    if suite.mode == "isolated":
        _input(suite, session, pid, "key", "ctrl+a")
    _input(suite, session, pid, "type", marker)


def _observe(suite, session, pid, counter, marker=None):
    def matches():
        values = set()
        for element in _find(suite, session, pid, "--text", "Counter:"):
            for key in ("title", "value", "description"):
                match = COUNTER.fullmatch(element.get(key) or "")
                if match:
                    values.add(int(match[1]))
        require(len(values) <= 1, f"{session} returned conflicting counters: {values!r}")
        if values:
            require(max(values) <= counter,
                    f"{session} counter overshot {counter}: {values!r}")
        if values != {counter}:
            return False
        if marker is None:
            return True
        elements = _find(suite, session, pid, "--role", "edit", "--text", "Text")
        return len(elements) == 1 and elements[0].get("value", "") == marker

    suite.eventually(matches, f"{session} PID {pid} counter {counter} and text {marker!r}", timeout=10)


def _capture(suite, session, pid):
    path = suite.output / f"load-{session}.png"
    path.unlink(missing_ok=True)
    data = suite.json("screenshot", "--pid", str(pid), "-o", str(path), session=session,
                      timeout=COMMAND_TIMEOUT)
    require(Path(data["path"]).resolve() == path.resolve(), f"{session} returned a different screenshot path: {data!r}")
    require(data.get("pid", pid) == pid and data.get("pids", [pid]) == [pid],
            f"{session} capture reported a different target: {data!r}")
    with path.open("rb") as image:
        header = image.read(24)
    require(len(header) == 24 and header[:8] == b"\x89PNG\r\n\x1a\n" and header[12:16] == b"IHDR",
            f"{session} capture did not write a PNG header")
    dimensions = struct.unpack(">II", header[16:24])
    require(all(dimensions) and dimensions == (data["width"], data["height"]),
            f"{session} PNG dimensions {dimensions!r} disagree with {data!r}")


def _reject_foreign(suite, session, foreign_pid):
    path = suite.output / f"load-foreign-{session}.png"
    require(not path.exists(), f"foreign-capture artifact already exists: {path}")

    def rejected(verb, *args):
        result = suite.json(verb, "--pid", str(foreign_pid), *args, session=session, expected=1,
                            timeout=COMMAND_TIMEOUT)
        require(result.get("ok") is False and "session" in result.get("error", "").lower(),
                f"{session} {verb} should refuse foreign PID {foreign_pid}: {result!r}")

    rejected("windows")
    rejected("screenshot", "-o", str(path))
    require(not path.exists(), f"{session} wrote a screenshot of foreign PID {foreign_pid}")
    rejected("type", "foreign-load-marker")
    rejected("quit")


def _launch(suite, session):
    data = suite.launch(session=session)
    require(type(data.get("pid")) is int and data["pid"] > 0 and data.get("mode") == suite.mode
            and bool(data.get("windows")), f"{session} did not launch a window in {suite.mode}: {data!r}")
    return data["pid"]


def _stop(suite, session, session_id, pid):
    def stopped():
        result = suite.json("stop", session=session, expected=(0, 1), timeout=COMMAND_TIMEOUT)
        # The daemon refuses before changing state if a peer command holds its
        # lifecycle lease. Any other stop failure must surface immediately.
        if result.get("ok") is False and result.get("error") == STOP_BUSY:
            return False
        require(result.get("ok") is True and result.get("session") == session_id
                and result.get("quit") == [pid], f"{session} did not stop PID {pid}: {result!r}")
        return True

    suite.eventually(stopped, f"{session} stop for PID {pid}", timeout=COMMAND_TIMEOUT)


def _restart_cycles(suite, session_ids, peer, report):
    for cycle in range(1, RESTART_CYCLES + 1):
        pid = _launch(suite, "a")
        with process_exit_probe(pid) as exited:
            owned = (pid, session_ids["a"])
            _inventory(suite, "a", session_ids["a"], [owned])
            _inventory(suite, "b", session_ids["b"], [peer])
            _inventory(suite, "a", session_ids["a"], [owned, peer], all_sessions=True)
            _stop(suite, "a", session_ids["a"], pid)
            suite.eventually(exited, f"restart cycle {cycle} fixture PID {pid} to exit")
        _inventory(suite, "a", session_ids["a"], [])
        _inventory(suite, "b", session_ids["b"], [peer], all_sessions=True)
        report["completedRestartCycles"] = cycle


def _exercise(suite, report):
    with ThreadPoolExecutor(max_workers=3, thread_name_prefix="backstage-load") as pool:
        session_ids = {}
        for session in SESSIONS:
            status = suite.json("status", session=session, timeout=COMMAND_TIMEOUT)
            require(Path(status["home"]).resolve() == suite.home.resolve(),
                    f"{session} status used the wrong Backstage profile: {status['home']!r}")
            session_ids[session] = status["session"]["id"]
            require(session_ids[session], f"{session} status did not identify its session")
            _inventory(suite, session, session_ids[session], [], all_sessions=True)
        require(session_ids["a"] != session_ids["b"], f"load sessions resolved to one ID: {session_ids!r}")
        report["sessions"] = session_ids

        pid_a, pid_b = _concurrent(pool, lambda: _launch(suite, "a"), lambda: _launch(suite, "b"))
        require(pid_a != pid_b, f"both sessions launched PID {pid_a}")
        pids = dict(zip(SESSIONS, (pid_a, pid_b)))
        report["pids"] = pids
        owned = {session: (pids[session], session_ids[session]) for session in SESSIONS}
        counters = dict.fromkeys(SESSIONS, 0)
        buttons = {}
        for session in SESSIONS:
            pid = pids[session]
            _inventory(suite, session, session_ids[session], [owned[session]])
            buttons[session] = _ref(suite, session, pid, "--text", "Increment")
            _observe(suite, session, pid, 0)
        _inventory(suite, "a", session_ids["a"], list(owned.values()), all_sessions=True)

        # Negative probes only address the two tracked fixtures. Prove default
        # and explicit ownership before attempting input or quit as a peer.
        _reject_foreign(suite, "a", pid_b)
        _reject_foreign(suite, "b", pid_a)
        for session in SESSIONS:
            _observe(suite, session, pids[session], 0, "")

        def type_and_capture(session, marker):
            _type(suite, session, pids[session], marker)
            _capture(suite, session, pids[session])

        def press(session):
            _input(suite, session, pids[session], "press", buttons[session])

        started = time.monotonic()
        duration = suite.soak_seconds
        try:
            for round_no in range(1, suite.iterations + 1):
                if round_no > 1 and duration and time.monotonic() - started >= duration:
                    break
                report["activeRound"] = round_no
                markers = {session: f"load-{session}-{round_no}" for session in SESSIONS}
                _concurrent(pool, lambda: type_and_capture("a", markers["a"]),
                            lambda: type_and_capture("b", markers["b"]))
                # Alternate the contended target. Compare exact state only
                # after every command in this batch has returned.
                contended = SESSIONS[(round_no - 1) % len(SESSIONS)]
                _concurrent(pool, lambda: press("a"), lambda: press("b"), lambda: press(contended))
                counters["a"] += 1
                counters["b"] += 1
                counters[contended] += 1
                for session in SESSIONS:
                    _observe(suite, session, pids[session], counters[session], markers[session])
                report["completedRounds"] = round_no
                report["verifiedCounters"] = dict(counters)
                report.pop("activeRound")
        finally:
            report["loadSeconds"] = time.monotonic() - started

        # Stage a final peer operation during a session stop. Check both
        # inventories only once the commands finish, then verify B's UI.
        final_marker = "load-b-after-a-stop"
        with process_exit_probe(pid_a) as a_exited, process_exit_probe(pid_b) as b_exited:
            _concurrent(pool, lambda: _stop(suite, "a", session_ids["a"], pid_a),
                        lambda: _type(suite, "b", pid_b, final_marker))
            suite.eventually(a_exited, f"stopped fixture PID {pid_a} to exit")
            _inventory(suite, "a", session_ids["a"], [])
            _restart_cycles(suite, session_ids, owned["b"], report)
            require(not b_exited(), f"restarting A terminated peer fixture PID {pid_b}")
            _observe(suite, "b", pid_b, counters["b"], final_marker)
            _stop(suite, "b", session_ids["b"], pid_b)
            suite.eventually(b_exited, f"stopped fixture PID {pid_b} to exit")
        _inventory(suite, "b", session_ids["b"], [], all_sessions=True)


def run(suite: Suite) -> None:
    require(suite.iterations >= 1, "load iterations must be positive")
    require(suite.soak_seconds >= 0, "load soak seconds must be nonnegative")
    report = {
        "mode": suite.mode,
        "iterationLimit": suite.iterations,
        "requestedSoakSeconds": suite.soak_seconds,
        "completedRounds": 0,
        "completedRestartCycles": 0,
        "outcome": "failed",
    }
    started = time.monotonic()
    try:
        _exercise(suite, report)
        elapsed = report["loadSeconds"]
        if suite.soak_seconds and elapsed < suite.soak_seconds:
            report["outcome"] = "partial"
            report["stopReason"] = "iteration-limit"
            suite.skip_case("soak-duration", f"completed {suite.iterations} rounds in {elapsed:.3f}s "
                            f"before the requested {suite.soak_seconds}s soak elapsed")
        else:
            report["outcome"] = "passed"
            report["stopReason"] = "soak-duration" if suite.soak_seconds else "iteration-limit"
    except SuiteSkip:
        report["outcome"] = "skipped"
        raise
    except BaseException as error:
        report["error"] = f"{type(error).__name__}: {error}"
        raise
    finally:
        report["elapsedSeconds"] = round(time.monotonic() - started, 3)
        path = suite.output / "load-summary.json"
        path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Load {report['outcome']}: {report['completedRounds']}/{suite.iterations} rounds "
              f"in {report.get('loadSeconds', 0):.3f}s, summary {path}", flush=True)
