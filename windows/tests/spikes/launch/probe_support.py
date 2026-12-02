"""Shared disposable fixture and native recorder setup."""

from __future__ import annotations

import ctypes
import json
import shutil
import subprocess
import sys
from contextlib import contextmanager
from ctypes import wintypes
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "suites"))
from support import Suite, require

FIXTURE = "backstage-launch-fixture.exe"
SHELL = "backstage-launch-shell.exe"
REPOSITORY_OUTPUT = Path(__file__).resolve().parents[3] / "test-results" / "launch"


def dump(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")


def check_desktop():
    shell = ctypes.WinDLL("shell32.dll")
    require(not shell.IsUserAnAdmin(), "run in a non-elevated guest session")
    kernel = ctypes.WinDLL("kernel32.dll", use_last_error=True)
    kernel.ProcessIdToSessionId.argtypes = (wintypes.DWORD, ctypes.POINTER(wintypes.DWORD))
    kernel.GetCurrentProcessId.restype = wintypes.DWORD
    kernel.GetCurrentThreadId.restype = wintypes.DWORD
    kernel.WTSGetActiveConsoleSessionId.restype = wintypes.DWORD
    session = wintypes.DWORD()
    if not kernel.ProcessIdToSessionId(kernel.GetCurrentProcessId(), ctypes.byref(session)):
        raise ctypes.WinError(ctypes.get_last_error())
    require(session.value != 0 and session.value == kernel.WTSGetActiveConsoleSessionId(),
            "run in the signed-in guest console session")

    user = ctypes.WinDLL("user32.dll", use_last_error=True)
    user.OpenInputDesktop.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    user.OpenInputDesktop.restype = wintypes.HANDLE
    user.GetThreadDesktop.argtypes = (wintypes.DWORD,)
    user.GetThreadDesktop.restype = wintypes.HANDLE
    user.GetUserObjectInformationW.argtypes = (
        wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.c_void_p,
    )
    user.CloseDesktop.argtypes = (wintypes.HANDLE,)
    desktop = user.OpenInputDesktop(0, False, 1)  # DESKTOP_READOBJECTS
    if not desktop:
        raise ctypes.WinError(ctypes.get_last_error())

    def name(handle):
        value = ctypes.create_unicode_buffer(256)
        if not user.GetUserObjectInformationW(handle, 2, value, ctypes.sizeof(value), None):
            raise ctypes.WinError(ctypes.get_last_error())
        return value.value

    try:
        require(name(desktop) == name(user.GetThreadDesktop(kernel.GetCurrentThreadId())) == "Default",
                "run on the unlocked default desktop")
    finally:
        user.CloseDesktop(desktop)


def qpc_frequency():
    ticks = ctypes.c_int64()
    kernel = ctypes.WinDLL("kernel32.dll", use_last_error=True)
    if not kernel.QueryPerformanceFrequency(ctypes.byref(ticks)):
        raise ctypes.WinError(ctypes.get_last_error())
    return ticks.value


class ProbeSuite(Suite):
    def __init__(self, *, experiment, cli, fixture, output):
        super().__init__(name=experiment, cli=cli, fixture=fixture, mode="display", output=output)
        self.directory = output / "fixtures"
        self.directory.mkdir()
        self.images = {}

    def image(self, role, source=None):
        if role not in self.images:
            directory = self.directory / role
            directory.mkdir()
            self.images[role] = Path(shutil.copyfile(source or self.fixture, directory / FIXTURE))
        return self.images[role]

    def launch_fixture(self, image, role, records, *args, options=(), hooked=False):
        old = self.fixture
        try:
            self.fixture = image
            route = "--strict=windows" if hooked else "--no-hook"
            result = self.launch(options=(route, *options),
                                 arguments=("--disposable-guest", role, records, *args))
        finally:
            self.fixture = old
        tier, containment = ("hooked", "windows") if hooked else ("best-effort", "best-effort")
        require((result.get("launchTier"), result.get("containment")) == (tier, containment),
                f"expected {tier} display launch, got {result}")
        return result


def fixture_record(directory, role, event, pid=None):
    path = directory / f"{role}-{event}.json"
    record = Suite.eventually(
        lambda: json.loads(path.read_text(encoding="utf-8")) if path.is_file() else None,
        f"{role} {event} fixture record", timeout=10,
    )
    require(record["role"] == role and record["event"] == event and
            type(record["pid"]) is int and record["pid"] > 0 and
            (pid is None or record["pid"] == pid), f"unexpected fixture identity: {record}")
    return record


def gate(directory, action):
    (directory / action).touch(exist_ok=False)


def call(argv, timeout=15):
    return subprocess.run(tuple(map(str, argv)), check=True, capture_output=True, text=True,
                          stdin=subprocess.DEVNULL, timeout=timeout,
                          creationflags=subprocess.CREATE_NO_WINDOW).stdout


@contextmanager
def process(argv, destination):
    with destination.open("wb") as stdout, destination.with_suffix(".stderr").open("wb") as stderr:
        child = subprocess.Popen(tuple(map(str, argv)), stdout=stdout, stderr=stderr,
                                 stdin=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
            child.wait(timeout=5)


def read_stream(path, *, partial=False):
    contents = path.read_bytes()
    if partial and not contents.endswith(b"\n"):
        contents = contents.rpartition(b"\n")[0]
    return [json.loads(line) for line in contents.splitlines()]


class Recorder:
    def __init__(self, stack, executable, destination, *arguments):
        self.destination = destination
        self.child = stack.enter_context(process((executable, *arguments), destination))
        Suite.eventually(lambda: self._progress(self.ready), f"{executable.name} readiness", timeout=10)

    def ready(self, rows):
        return rows and rows[0]["event"] == "ready"

    def _progress(self, selector):
        rows = read_stream(self.destination, partial=True)
        if self.child.poll() is not None:
            raise AssertionError(f"recorder stopped early, see {self.destination}")
        return selector(rows)

    def await_activity(self, selector, description):
        return Suite.eventually(lambda: self._progress(selector), description, timeout=8)

    def finish(self):
        result = self.child.wait(timeout=45)
        require(result == 0, f"recorder exited {result}, see {self.destination}")
        rows = read_stream(self.destination)
        require(self.ready(rows) and rows[-1]["event"] == "done",
                f"missing recorder start or completion, see {self.destination}")
        return rows
