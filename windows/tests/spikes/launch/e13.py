"""Select an E13 fixture pair and preserve its first-window evidence."""

from __future__ import annotations

import ctypes
from ctypes import wintypes
from pathlib import Path

import e9
from probe_support import FIXTURE, require

TARGETS = {
    "x64": "x86_64-pc-windows-msvc",
    "x86": "i686-pc-windows-msvc",
    "arm64": "aarch64-pc-windows-msvc",
    "arm64ec": "arm64ec-pc-windows-msvc",
}
HOST_ABIS = {"x64": ("x64", "x86"), "arm64": ("arm64", "arm64ec", "x64", "x86")}


def host_abi():
    kernel = ctypes.WinDLL("kernel32.dll", use_last_error=True)
    kernel.GetCurrentProcess.restype = wintypes.HANDLE
    kernel.IsWow64Process2.argtypes = (wintypes.HANDLE, ctypes.POINTER(ctypes.c_ushort),
                                      ctypes.POINTER(ctypes.c_ushort))
    process = ctypes.c_ushort()
    machine = ctypes.c_ushort()
    if not kernel.IsWow64Process2(kernel.GetCurrentProcess(), ctypes.byref(process), ctypes.byref(machine)):
        raise ctypes.WinError(ctypes.get_last_error())
    host = {0x8664: "x64", 0xAA64: "arm64"}.get(machine.value)
    require(host is not None, f"unsupported E13 host machine {machine.value:#06x}")
    return host


def fixture_for(abi):
    return Path(__file__).resolve().parent / "target" / TARGETS[abi] / "debug" / FIXTURE


def measure(suite, pixel, events, race_output, host, parent, child):
    result = e9.measure(suite, pixel, events, race_output, child_fixture=fixture_for(child), hooked=True)
    result.update(hostAbi=host, parentAbi=parent, childAbi=child)
    # Fixture times and a strict launch result do not supply per-process loader acknowledgments.
    if result["status"] == "passed":
        result["status"] = "inconclusive"
        result["reason"] = "WS5 must correlate its real acknowledgments with both first-window records"
    return result
