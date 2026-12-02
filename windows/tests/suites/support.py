"""Run Windows mechanism checks against one disposable Backstage home."""

from __future__ import annotations

import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import subprocess
from threading import Lock
import time
from uuid import uuid4


class SuiteSkip(Exception):
    """An external prerequisite for this entire suite is unavailable."""


def require(condition, message):
    if not condition:
        raise AssertionError(message)


class ProcessWait:
    """Wait for the exact process returned by a successful fixture launch."""

    def __init__(self, pid):
        kernel = ctypes.WinDLL("kernel32.dll", use_last_error=True)
        self._close = kernel.CloseHandle
        self._close.argtypes = (wintypes.HANDLE,)
        self._close.restype = wintypes.BOOL
        self._wait = kernel.WaitForSingleObject
        self._wait.argtypes = (wintypes.HANDLE, wintypes.DWORD)
        self._wait.restype = wintypes.DWORD
        open_process = kernel.OpenProcess
        open_process.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
        open_process.restype = wintypes.HANDLE
        self.pid = pid
        self.handle = open_process(0x00100000, False, pid)  # SYNCHRONIZE
        if not self.handle:
            error = ctypes.get_last_error()
            if error != 87:  # Windows returns ERROR_INVALID_PARAMETER for an absent PID.
                raise ctypes.WinError(error)

    def exited(self):
        if not self.handle:
            return True
        result = self._wait(self.handle, 0)
        if result == 0:  # WAIT_OBJECT_0
            return True
        if result == 258:  # WAIT_TIMEOUT
            return False
        raise ctypes.WinError(ctypes.get_last_error())

    def close(self):
        if self.handle:
            self._close(self.handle)
            self.handle = None


class Suite:
    def __init__(self, *, name, cli, fixture, mode, output, evidence=None,
                 fixture_arguments=(), iterations=8, soak_seconds=0):
        self.name = name
        self.cli = cli
        self.fixture = fixture
        self.mode = mode
        self.output = output
        self.evidence = evidence
        self.iterations = iterations
        self.soak_seconds = soak_seconds
        self._fixture_arguments = tuple(fixture_arguments)
        self.output.mkdir()
        self.home = output / "state"
        self.home.mkdir()
        profile = output / "profile"
        roaming = profile / "AppData" / "Roaming"
        local = profile / "AppData" / "Local"
        roaming.mkdir(parents=True)
        local.mkdir()
        self._env = {key: value for key, value in os.environ.items()
                     if not key.upper().startswith("BACKSTAGE_")}
        self._env.update({
            "BACKSTAGE_HOME": str(self.home),
            "BACKSTAGE_MODE": mode,
            "BACKSTAGE_TRAY": "off",
            "HOME": str(profile),
            "USERPROFILE": str(profile),
            "APPDATA": str(roaming),
            "LOCALAPPDATA": str(local),
            "XDG_CONFIG_HOME": str(profile / ".config"),
        })
        self._session_prefix = f"phase6-{name}-{uuid4().hex[:12]}"
        self._lock = Lock()
        self._calls = 0
        self._processes = []
        self._verified_scope = False
        self.skipped = []

    def session_id(self, session):
        return f"{self._session_prefix}-{session}"

    def skip_case(self, name, reason):
        require(isinstance(name, str) and name.strip() and isinstance(reason, str) and reason.strip(),
                "a skipped check needs its name and reason")
        with self._lock:
            require(all(case["name"] != name for case in self.skipped), f"duplicate skipped check: {name}")
            self.skipped.append({"name": name, "reason": reason})

    def _record(self, event, **fields):
        with self._lock:
            self._calls += 1
            with (self.output / "commands.jsonl").open("a", encoding="utf-8") as log:
                log.write(json.dumps({"call": self._calls, "event": event, **fields}) + "\n")

    def command(self, *argv, session="a", timeout=20, expected=0, env=None):
        """Run one local test CLI command, returning and logging its exact exit status."""
        environment = dict(self._env)
        for key, value in (env or {}).items():
            canonical_key = key.upper()
            require(canonical_key.startswith("BACKSTAGE_"), f"unsupported test override: {key}")
            require(canonical_key not in self._env and canonical_key != "BACKSTAGE_SESSION",
                    f"test cannot override its process scope: {key}")
            environment[canonical_key] = str(value)
        environment["BACKSTAGE_SESSION"] = self.session_id(session)
        arguments = [str(arg) for arg in argv]
        started = time.monotonic()
        try:
            result = subprocess.run(
                [str(self.cli), *arguments], cwd=self.fixture.parent, env=environment,
                stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout, check=False,
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
        except (OSError, subprocess.TimeoutExpired) as error:
            self._record("command-error", args=arguments, session=environment["BACKSTAGE_SESSION"],
                         duration=time.monotonic() - started, error=str(error))
            raise

        stdout = result.stdout.decode("utf-8", "replace")
        stderr = result.stderr.decode("utf-8", "replace")
        self._record("command", args=arguments, session=environment["BACKSTAGE_SESSION"],
                     duration=time.monotonic() - started, expected=expected, exitCode=result.returncode,
                     stdout=stdout, stderr=stderr)
        codes = (expected,) if isinstance(expected, int) else expected
        if codes is not None and result.returncode not in codes:
            raise AssertionError(f"{arguments!r} returned {result.returncode}, expected {codes}: "
                                 f"{stdout[:700]} {stderr[:700]}")
        return result

    def json(self, *argv, **kwargs):
        result = self.command(*argv, **kwargs)
        try:
            data = json.loads(result.stdout)
        except (UnicodeError, ValueError) as error:
            raise AssertionError(f"{argv!r} did not return valid JSON: {result.stdout[:700]!r}") from error
        require(isinstance(data, dict), f"{argv!r} must return a JSON object")
        return data

    def launch(self, session="a", options=(), arguments=()):
        args = ["launch", str(self.fixture), "--mode", self.mode, *options]
        fixture_arguments = (*self._fixture_arguments, *arguments)
        if fixture_arguments:
            args.extend(("--", *fixture_arguments))
        result = self.json(*args, session=session, timeout=60)
        pid = result.get("pid")
        require(type(pid) is int and 0 < pid <= 0xFFFFFFFF, f"launch returned an invalid fixture PID: {result}")
        with self._lock:
            self._processes.append(ProcessWait(pid))
        require(result.get("ok") is True and result.get("mode") == self.mode, f"unexpected launch result: {result}")
        return result

    @staticmethod
    def eventually(fn, description, timeout=10):
        deadline = time.monotonic() + timeout
        while True:
            value = fn()
            if value:
                return value
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise AssertionError(f"timed out waiting for {description}")
            time.sleep(min(0.1, remaining))

    def _checked_status(self):
        result = self.json("status", session="runner")
        actual = result.get("home")
        require(isinstance(actual, str) and Path(actual).resolve() == self.home,
                f"CLI is using another Backstage home: {actual!r}")
        require(result.get("ok") is True and "daemon" in result,
                f"Backstage could not verify the disposable home: {result}")
        return result

    def preflight(self):
        result = self._checked_status()
        require(result["daemon"] is None, "a daemon already owns the new Backstage test home")
        self._verified_scope = True

    def cleanup(self):
        try:
            if not self._verified_scope:
                return
            state = self.home / "daemon.json"
            if state.is_file() and self._checked_status()["daemon"] is not None:
                stopped = self.json("stop", "--all", session="runner", timeout=30)
                require(stopped.get("ok") is True, f"disposable daemon cleanup failed: {stopped}")
            self.eventually(lambda: not state.exists(), "disposable daemon state removal", timeout=15)
            self.eventually(lambda: all(proc.exited() for proc in self._processes),
                            "every tracked fixture process to exit", timeout=15)
            require(self.json("list", "--all", session="runner").get("apps") == [],
                    "the disposable home still lists managed apps")
        finally:
            for proc in self._processes:
                proc.close()
