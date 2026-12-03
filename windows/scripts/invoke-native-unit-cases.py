#!/usr/bin/env python3
"""Run exact cases from a pinned AMD64 Rust unit executable in the limited console."""

import argparse
import ctypes as c
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import time


def token_context():
    kernel = c.WinDLL("kernel32", use_last_error=True)
    advapi = c.WinDLL("advapi32", use_last_error=True)
    kernel.IsWow64Process2.argtypes = [w.HANDLE, c.POINTER(w.USHORT), c.POINTER(w.USHORT)]
    kernel.GetCurrentProcess.restype = w.HANDLE
    kernel.ProcessIdToSessionId.argtypes = [w.DWORD, c.POINTER(w.DWORD)]
    kernel.WTSGetActiveConsoleSessionId.restype = w.DWORD
    kernel.CloseHandle.argtypes = [w.HANDLE]
    advapi.OpenProcessToken.argtypes = [w.HANDLE, w.DWORD, c.POINTER(w.HANDLE)]
    advapi.GetTokenInformation.argtypes = [w.HANDLE, c.c_int, c.c_void_p, w.DWORD, c.POINTER(w.DWORD)]
    advapi.GetSidSubAuthorityCount.argtypes = [c.c_void_p]
    advapi.GetSidSubAuthorityCount.restype = c.POINTER(c.c_ubyte)
    advapi.GetSidSubAuthority.argtypes = [c.c_void_p, w.DWORD]
    advapi.GetSidSubAuthority.restype = c.POINTER(w.DWORD)
    process_machine = w.USHORT()
    native_machine = w.USHORT()
    if not kernel.IsWow64Process2(kernel.GetCurrentProcess(), c.byref(process_machine), c.byref(native_machine)):
        raise c.WinError(c.get_last_error())
    session = w.DWORD()
    token = w.HANDLE()
    if not kernel.ProcessIdToSessionId(os.getpid(), c.byref(session)):
        raise c.WinError(c.get_last_error())
    if not advapi.OpenProcessToken(kernel.GetCurrentProcess(), 8, c.byref(token)):
        raise c.WinError(c.get_last_error())
    try:
        length = w.DWORD()
        advapi.GetTokenInformation(token, 25, None, 0, c.byref(length))
        label = c.create_string_buffer(length.value)
        if not advapi.GetTokenInformation(token, 25, label, len(label), c.byref(length)):
            raise c.WinError(c.get_last_error())
        sid = c.cast(label, c.POINTER(c.c_void_p))[0]
        integrity = advapi.GetSidSubAuthority(sid, advapi.GetSidSubAuthorityCount(sid)[0] - 1)[0]
        elevated = w.DWORD()
        if not advapi.GetTokenInformation(token, 20, c.byref(elevated), c.sizeof(elevated), c.byref(length)):
            raise c.WinError(c.get_last_error())
    finally:
        kernel.CloseHandle(token)
    return {
        "processMachine": process_machine.value,
        "nativeMachine": native_machine.value,
        "computerName": os.environ["COMPUTERNAME"],
        "session": session.value,
        "activeConsole": kernel.WTSGetActiveConsoleSessionId(),
        "integrity": integrity,
        "elevated": bool(elevated.value),
    }


CASE = re.compile(r"^[A-Za-z_][A-Za-z_0-9]*(?:::[A-Za-z_][A-Za-z_0-9]*)*$")
SUMMARY = re.compile(
    r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; "
    r"(\d+) ignored; (\d+) measured; (\d+) filtered out;", re.MULTILINE
)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def save(path, data):
    with path.open("x", encoding="utf-8") as stream:
        json.dump(data, stream, indent=2)
        stream.write("\n")


def run_process(output, name, image, args, timeout):
    receipt = {"arguments": args, "timeoutSeconds": timeout}
    started = time.monotonic()
    with (output / f"{name}.stdout.txt").open("xb") as stdout, (
        output / f"{name}.stderr.txt"
    ).open("xb") as stderr:
        child = subprocess.Popen(
            [str(image), *args], cwd=image.parent, stdin=subprocess.DEVNULL,
            stdout=stdout, stderr=stderr, creationflags=subprocess.CREATE_NO_WINDOW,
        )
        try:
            save(output / f"{name}.start.json", {**receipt, "pid": child.pid})
            try:
                child.wait(timeout=timeout)
                receipt["timedOut"] = False
            except subprocess.TimeoutExpired:
                receipt["timedOut"] = True
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)
    receipt.update(pid=child.pid, exitCode=child.returncode, elapsedSeconds=round(time.monotonic() - started, 3))
    save(output / f"{name}.exit.json", receipt)
    stdout = (output / f"{name}.stdout.txt").read_text(encoding="utf-8", errors="replace")
    return receipt, stdout


def list_cases(output, image, name, timeout, filters=()):
    receipt, stdout = run_process(output, name, image, ["--list", "--format", "terse", *filters], timeout)
    if receipt["timedOut"] or receipt["exitCode"] != 0:
        raise RuntimeError(f"{name} did not join successfully")
    names = []
    for line in stdout.splitlines():
        case, separator, kind = line.rpartition(": ")
        if not separator or kind != "test" or not CASE.fullmatch(case) or case in names:
            raise ValueError(f"Unexpected or duplicate libtest listing entry: {line!r}")
        names.append(case)
    return names


def run_cases(args, result):
    import winreg

    context = token_context()
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion") as key:
        context["windowsBuild"] = f"{sys.getwindowsversion().build}.{winreg.QueryValueEx(key, 'UBR')[0]}"
    save(args.output / "token.json", context)
    if (context["nativeMachine"] != 0x8664 or context["processMachine"] != 0
            or context["session"] == 0 or context["session"] != context["activeConsole"]
            or context["integrity"] != 0x2000 or context["elevated"]):
        raise RuntimeError("Expected native AMD64 and medium integrity in the active console")
    if sha256(args.image) != args.sha256:
        raise ValueError("Unexpected test executable SHA-256")
    with args.image.open("rb") as stream:
        dos = stream.read(64)
        if dos[:2] != b"MZ":
            raise ValueError("Expected a DOS header")
        stream.seek(struct.unpack_from("<I", dos, 60)[0])
        pe = stream.read(26)
    if (pe[:6] != b"PE\0\0\x64\x86" or pe[24:26] != b"\x0b\x02"
            or struct.unpack_from("<H", pe, 22)[0] & 0x2002 != 0x0002):
        raise ValueError("Expected an AMD64 PE executable")

    all_cases = list_cases(args.output, args.image, "list-all", args.timeout)
    ignored = list_cases(args.output, args.image, "list-ignored", args.timeout, ["--ignored"])
    if not all_cases or not set(ignored) <= set(all_cases):
        raise ValueError("Invalid libtest inventory")
    runnable = [case for case in all_cases if case not in ignored]
    selected = args.case or runnable
    if not selected or len(set(selected)) != len(selected) or not set(selected) <= set(runnable):
        raise ValueError("Selected cases must be distinct runnable tests from this image")
    result.update(inventory=all_cases, ignored=ignored, selected=selected)
    for case in selected:
        name = f"case-{all_cases.index(case) + 1:03}"
        receipt, stdout = run_process(
            args.output, name, args.image, ["--exact", case, "--test-threads=1", "--color", "never"],
            args.timeout,
        )
        passed = (
            not receipt["timedOut"] and receipt["exitCode"] == 0
            and SUMMARY.findall(stdout) == [("ok", "1", "0", "0", "0", str(len(all_cases) - 1))]
            and f"test {case} ... ok" in stdout.splitlines()
        )
        evidence = {"case": case, "passed": passed, "stdout": f"{name}.stdout.txt", **receipt}
        save(args.output / f"{name}.result.json", evidence)
        result["cases"].append(evidence)
    result["complete"] = len(selected) == len(runnable)
    result["ok"] = all(case["passed"] for case in result["cases"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path)
    parser.add_argument("sha256")
    parser.add_argument("output", type=Path, help="New directory for this attempt")
    parser.add_argument("--case", action="append", help="Exact test name, repeatable")
    parser.add_argument("--timeout", type=int, default=120, help="Seconds per process")
    args = parser.parse_args()
    if not re.fullmatch(r"[a-f0-9]{64}", args.sha256) or args.timeout <= 0:
        parser.error("expected a lowercase SHA-256 and positive timeout")
    if os.name != "nt":
        parser.error("expected native Windows")
    args.image = args.image.resolve(strict=True)
    args.output.mkdir()
    result = {"image": str(args.image), "sha256": args.sha256, "cases": [], "complete": False, "ok": False}
    try:
        run_cases(args, result)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        result["error"] = str(error)
    save(args.output / "summary.json", result)
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
