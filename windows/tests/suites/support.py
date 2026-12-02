"""Run Windows mechanism checks against one disposable Backstage home."""

from __future__ import annotations

import ctypes
from ctypes import wintypes
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
from threading import Lock
import time
from uuid import uuid4

if __package__:
    from .guest import system_powershell
else:
    from guest import system_powershell


class SuiteSkip(Exception):
    """An external prerequisite for this entire suite is unavailable."""


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def daemon_task_suffix(canonical_home):
    # Match backstage_ipc::daemon_task_name, including its unpadded hexadecimal hash.
    path = str(canonical_home).replace('/', '\\')
    if path.startswith('\\\\?\\'):
        path = path[4:]
    elif path.startswith('\\\\'):
        path = 'UNC\\' + path[2:]
    digest = sha256(path.rstrip('\\').lower().encode('utf-8')).digest()
    return f"{int.from_bytes(digest[:8], 'big'):x}"


class ProcessWait:
    """Wait for the exact process returned by a successful fixture launch."""

    def __init__(self, pid, started_at=None):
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
        access = 0x00100000  # SYNCHRONIZE
        if started_at is not None:
            access |= 0x1000  # PROCESS_QUERY_LIMITED_INFORMATION
        self.handle = open_process(access, False, pid)
        if not self.handle:
            error = ctypes.get_last_error()
            if error != 87:  # Windows returns ERROR_INVALID_PARAMETER for an absent PID.
                raise ctypes.WinError(error)
        elif started_at is not None:
            get_times = kernel.GetProcessTimes
            get_times.argtypes = (wintypes.HANDLE, *([ctypes.POINTER(wintypes.FILETIME)] * 4))
            get_times.restype = wintypes.BOOL
            created, exited, kernel_time, user = (wintypes.FILETIME() for _ in range(4))
            if not get_times(self.handle, ctypes.byref(created), ctypes.byref(exited),
                             ctypes.byref(kernel_time), ctypes.byref(user)):
                error = ctypes.get_last_error()
                self.close()
                raise ctypes.WinError(error)
            if (created.dwHighDateTime << 32 | created.dwLowDateTime) != started_at:
                self.close()  # This PID now belongs to a different process.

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


class DisposableDaemon:
    """Own only the daemon and scheduled task for a fresh test home."""

    def __init__(self, home, cli, record_task=None):
        self.home = home
        self.cli = cli
        self.verified = False
        self._record_task = record_task
        self._lock = Lock()
        self._processes = {}
        self._state = home / "daemon.json"

    def _checked_status(self, status):
        result = status()
        actual = result.get("home")
        require(isinstance(actual, str) and Path(actual).resolve() == self.home,
                f"CLI is using another Backstage home: {actual!r}")
        require(result.get("ok") is True and "daemon" in result,
                f"Backstage could not verify the disposable home: {result}")
        return result

    def preflight(self, status, *, prepared_task=False):
        result = self._checked_status(status)
        require(result["daemon"] is None, "a daemon already owns the new Backstage test home")
        self._task_home = result["home"]
        self._task_executable = self.cli.with_name("backstage-tray.exe").resolve(strict=True)
        self._task_suffix = daemon_task_suffix(self.home.resolve())
        self._task("Inspect" if prepared_task else "Preflight")
        self.verified = True

    def remember(self):
        # Hold a handle even if the discovery file disappears before cleanup starts.
        try:
            state = json.loads(self._state.read_text(encoding="utf-8"))
        except FileNotFoundError:
            return
        pid, started_at = state.get("pid"), state.get("started_at")
        require(type(pid) is int and 0 < pid <= 0xFFFFFFFF and type(started_at) is int and started_at > 0,
                "the disposable daemon discovery record has no process identity")
        identity = (pid, started_at)
        with self._lock:
            if identity not in self._processes:
                self._processes[identity] = ProcessWait(pid, started_at)

    def _task(self, operation):
        state = system_powershell(
            Path(__file__).with_name("SuiteTask.ps1"), "-Operation", operation,
            "-HomeSuffix", self._task_suffix,
            "-SuiteHome", self._task_home, "-Executable", self._task_executable,
        )
        expected = {"Preflight": {"absent"}, "Inspect": {"verified"},
                    "Cleanup": {"absent", "deleted"}}[operation]
        require(state in expected, f"scheduled task {operation} returned unexpected evidence: {state!r}")
        if self._record_task is not None:
            self._record_task(operation=operation, state=state)

    def cleanup(self, status, stop, *, keep_task=False):
        require(self.verified, "disposable daemon cleanup requires successful preflight")
        self.remember()
        if self._state.is_file() and self._checked_status(status)["daemon"] is not None:
            stopped = stop()
            require(stopped.get("ok") is True, f"disposable daemon cleanup failed: {stopped}")
        eventually(lambda: not self._state.exists(), "disposable daemon state removal", timeout=15)
        # The daemon joins its task registration thread after serve drops daemon.json.
        eventually(lambda: all(proc.exited() for proc in self._processes.values()),
                   "disposable daemon processes and task registration to exit", timeout=15)
        self._task("Inspect" if keep_task else "Cleanup")

    def close(self):
        for proc in self._processes.values():
            proc.close()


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
        self._daemon = DisposableDaemon(
            self.home, self.cli, record_task=lambda **result: self._record("scheduled-task", **result)
        )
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
        verb = arguments[0] if arguments else None
        if self._daemon.verified and verb == "stop":
            self._daemon.remember()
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
        finally:
            if self._daemon.verified and verb in {"start", "launch"}:
                self._daemon.remember()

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

    eventually = staticmethod(eventually)

    def _status(self):
        return self.json("status", session="runner")

    def preflight(self):
        self._daemon.preflight(self._status)

    def cleanup(self):
        try:
            if not self._daemon.verified:
                return
            self._daemon.cleanup(
                self._status, lambda: self.json("stop", "--all", session="runner", timeout=30)
            )
            self.eventually(lambda: all(proc.exited() for proc in self._processes),
                            "every tracked fixture process to exit", timeout=15)
            require(self.json("list", "--all", session="runner").get("apps") == [],
                    "the disposable home still lists managed apps")
        finally:
            for proc in self._processes:
                proc.close()
            self._daemon.close()
