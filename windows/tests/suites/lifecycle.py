"""Exercise Windows launch, ownership, and session cleanup through the CLI."""

from contextlib import contextmanager
import ctypes
from ctypes import wintypes

from support import Suite, require


@contextmanager
def process_exit_probe(pid):
    """Hold a wait-only handle so the exit check survives PID reuse."""
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.WaitForSingleObject.argtypes = (wintypes.HANDLE, wintypes.DWORD)
    kernel.WaitForSingleObject.restype = wintypes.DWORD
    kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    kernel.CloseHandle.restype = wintypes.BOOL

    synchronize = 0x00100000
    handle = kernel.OpenProcess(synchronize, False, pid)
    if not handle:
        raise OSError(f"cannot observe test PID {pid}: {ctypes.WinError(ctypes.get_last_error())}")

    def exited():
        result = kernel.WaitForSingleObject(handle, 0)
        if result == 0:  # WAIT_OBJECT_0
            return True
        if result == 258:  # WAIT_TIMEOUT
            return False
        raise OSError(f"cannot wait on test PID {pid}: {ctypes.WinError(ctypes.get_last_error())}")

    try:
        require(not exited(), f"test PID {pid} already exited")
        yield exited
    finally:
        kernel.CloseHandle(handle)


def inventory(suite, session="a", *, all_sessions=False):
    args = ("--all",) if all_sessions else ()
    result = suite.json("list", *args, session=session)
    require(isinstance(result.get("session"), str) and result["session"], f"invalid list session: {result}")
    apps = result["apps"]
    by_pid = {app["pid"]: app for app in apps}
    require(len(by_pid) == len(apps), f"duplicate PIDs in list: {result}")
    return result["session"], by_pid


def require_refusal(suite, *argv, session="a"):
    result = suite.json(*argv, session=session, expected=1)
    require(result.get("ok") is False, f"{argv} did not return a structured refusal: {result}")
    return result


def launch(suite, session):
    options = ("--strict",) if suite.mode == "isolated" else ()
    result = suite.launch(session=session, options=options)
    pid = result.get("pid")
    require(type(pid) is int and pid > 0, f"invalid launch PID: {result}")
    require(result.get("mode") == suite.mode, f"expected launch mode {suite.mode}: {result}")
    require(isinstance(result.get("modeReason"), str) and result["modeReason"].strip(),
            f"launch did not explain its mode: {result}")
    allowed = {"full"} if suite.mode == "isolated" else {"windows", "best-effort"}
    require(result.get("containment") in allowed, f"unexpected launch containment: {result}")
    return pid


def check_policy(suite):
    original = suite.json("settings")
    bad_mode = require_refusal(suite, "settings", "mode", "invalid-suite-mode")
    require("mode" in bad_mode.get("error", "").lower(), f"expected a mode validation error: {bad_mode}")
    require(suite.json("settings")["mode"] == original["mode"], "invalid setting changed the stored mode")

    invalid = require_refusal(suite, "launch", str(suite.fixture), "--mode", "invalid-suite-mode")
    require("mode" in invalid.get("error", "").lower(), f"expected a launch mode validation error: {invalid}")
    if suite.mode == "display":
        strict = require_refusal(suite, "launch", str(suite.fixture), "--mode", "display", "--strict")
        diagnostic = strict.get("error", "").lower()
        require(any(word in diagnostic for word in ("strict", "containment", "full", "isolated")),
                f"expected an explanation for full containment refusal in display mode: {strict}")

    else:
        display = require_refusal(suite, "launch", str(suite.fixture), "--mode", "isolated", "--display", "1")
        require(display.get("needs") == "display" or "display" in display.get("error", "").lower(),
                f"expected an explanation for display selection refusal in isolated mode: {display}")

    for session in ("a", "b"):
        _, apps = inventory(suite, session)
        require(not apps, f"session {session} has registered apps after refused commands: {apps}")


def check_ownership(suite, pid_a, pid_b):
    owner_a, apps_a = inventory(suite, "a")
    owner_b, apps_b = inventory(suite, "b")
    require(owner_a != owner_b, f"both CLI sessions resolved to {owner_a!r}")
    require(set(apps_a) == {pid_a} and set(apps_b) == {pid_b},
            f"session lists did not isolate test apps: {apps_a}, {apps_b}")

    for session, owner, pid in (("a", owner_a, pid_a), ("b", owner_b, pid_b)):
        status = suite.json("status", session=session)
        require(status["session"] == {"id": owner, "from": "BACKSTAGE_SESSION"},
                f"unexpected session resolution: {status['session']}")
        _, shared = inventory(suite, session, all_sessions=True)
        require({pid_a, pid_b} <= shared.keys(), f"list --all omitted a test fixture: {shared}")
        require(shared[pid_a]["session"] == owner_a and shared[pid_b]["session"] == owner_b,
                f"list --all lost fixture ownership: {shared}")
        require(shared[pid]["mode"] == suite.mode, f"registered mode changed: {shared[pid]}")
        suite.command("logs", "--pid", str(pid), session=session)

    for session, foreign_pid in (("a", pid_b), ("b", pid_a)):
        for verb in ("logs", "windows", "quit"):
            result = require_refusal(suite, verb, "--pid", str(foreign_pid), session=session)
            require("session" in result.get("error", "").lower(),
                    f"{verb} failed for a reason other than foreign ownership: {result}")
    return owner_a


def check_mode_settings(suite, pid_a, pid_b):
    original_mode = suite.json("settings")["mode"]
    other_mode = "isolated" if suite.mode == "display" else "display"
    try:
        for mode in ("automatic", suite.mode, other_mode):
            changed = suite.json("settings", "mode", mode)
            require(changed.get("ok") is True and changed.get("mode") == mode,
                    f"settings did not accept mode {mode}: {changed}")
            require(suite.json("settings", session="b")["mode"] == mode,
                    f"mode {mode} was not saved or is not visible to another session")
            _, shared = inventory(suite, all_sessions=True)
            for pid in (pid_a, pid_b):
                require(shared[pid]["mode"] == suite.mode, f"changing the setting moved PID {pid}: {shared[pid]}")
    finally:
        restored = suite.json("settings", "mode", original_mode)
        require(restored.get("ok") is True and restored.get("mode") == original_mode,
                f"could not restore mode setting {original_mode}: {restored}")


def check_idle_stop(suite, owner):
    original = suite.json("settings")["autoHide"]
    require(type(original) is bool, f"invalid auto-hide setting: {original!r}")
    started = suite.json("start")
    daemon_pid = started.get("pid")
    require(started.get("ok") is True and type(daemon_pid) is int and daemon_pid > 0,
            f"could not identify the daemon: {started}")
    try:
        with process_exit_probe(daemon_pid) as daemon_exited:
            for auto_hide in (False, True):
                changed = suite.json("settings", "auto-hide", "on" if auto_hide else "off")
                require(changed.get("autoHide") is auto_hide, f"auto-hide did not change: {changed}")
                stopped = suite.json("stop")
                require(stopped.get("ok") is True and stopped.get("session") == owner
                        and stopped.get("quit") == [],
                        f"idle session stop should report no apps terminated: {stopped}")
                if not auto_hide:
                    daemon = suite.json("status")["daemon"]
                    require(not daemon_exited() and isinstance(daemon, dict) and daemon.get("pid") == daemon_pid,
                            f"auto-hide off did not keep the same daemon running: {daemon}")
            suite.eventually(daemon_exited, "the idle daemon to exit after session stop with auto-hide on")
            require(suite.json("status")["daemon"] is None, "status reports a daemon after idle stop")
    finally:
        restored = suite.json("settings", "auto-hide", "on" if original else "off")
        require(restored.get("autoHide") is original, f"could not restore auto-hide: {restored}")


def run(suite: Suite) -> None:
    check_policy(suite)
    pid_a = launch(suite, "a")
    pid_b = launch(suite, "b")
    require(pid_a != pid_b, f"two launches reused PID {pid_a}")
    with process_exit_probe(pid_a) as a_exited, process_exit_probe(pid_b) as b_exited:
        owner_a = check_ownership(suite, pid_a, pid_b)
        require(not a_exited() and not b_exited(), "a cross-session refusal terminated a fixture")
        check_mode_settings(suite, pid_a, pid_b)

        a_quit = suite.json("quit", "--pid", str(pid_a), session="a")
        require(a_quit.get("ok") is True, f"graceful quit failed: {a_quit}")
        suite.eventually(a_exited, f"gracefully quit fixture PID {pid_a} to exit")
        suite.eventually(lambda: not inventory(suite, "a")[1], "A's quit fixture to leave the registry")

        replacement = launch(suite, "a")
        with process_exit_probe(replacement) as replacement_exited:
            daemon = suite.json("status", session="b")["daemon"]
            require(isinstance(daemon, dict) and daemon.get("pid"), f"expected an active daemon: {daemon}")
            for expected_pids in ([replacement], []):
                stopped = suite.json("stop", session="a")
                require(stopped.get("ok") is True and stopped.get("session") == owner_a
                        and stopped.get("quit") == expected_pids,
                        f"session stop should report terminating {expected_pids}: {stopped}")
                suite.eventually(replacement_exited, f"stopped fixture PID {replacement} to exit")
                suite.eventually(lambda: not inventory(suite, "a")[1], "A's stopped fixture to leave the registry")
                require(not b_exited() and set(inventory(suite, "b")[1]) == {pid_b},
                        "stopping A disrupted B's live app")
                current = suite.json("status", session="b")["daemon"]
                require(isinstance(current, dict) and current.get("pid") == daemon["pid"],
                        f"stopping A disrupted the daemon while B still had work: {current}")

        b_quit = suite.json("quit", "--force", "--pid", str(pid_b), session="b")
        require(b_quit.get("ok") is True, f"forced quit failed: {b_quit}")
        suite.eventually(b_exited, f"force-quit fixture PID {pid_b} to exit")
        suite.eventually(lambda: not inventory(suite, "b")[1], "B's quit fixture to leave the registry")
        _, remaining = inventory(suite, all_sessions=True)
        require(not {pid_a, pid_b, replacement}.intersection(remaining),
                f"list --all retained a terminated fixture: {remaining}")

    check_idle_stop(suite, owner_a)
    suite.skip_case("daemon-crash-and-restart", "Requires interrupting the daemon and observing recovery.")
    suite.skip_case("visible-handoff", "Requires a visible desktop handoff and independent observation.")
