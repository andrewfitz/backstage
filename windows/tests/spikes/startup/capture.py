"""Bound captured Windows start, including EOF after the immediate client exits."""

import ctypes
from ctypes import wintypes
import os
import subprocess
import time


def available_bytes(stream):
    import msvcrt

    kernel = ctypes.WinDLL("kernel32.dll", use_last_error=True)
    peek = kernel.PeekNamedPipe
    peek.argtypes = (wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD,
                     ctypes.c_void_p, ctypes.POINTER(wintypes.DWORD), ctypes.c_void_p)
    peek.restype = wintypes.BOOL
    available = wintypes.DWORD()
    if peek(msvcrt.get_osfhandle(stream.fileno()), None, 0, None, ctypes.byref(available), None):
        return available.value
    error = ctypes.get_last_error()
    if error in {109, 232, 233}:  # Broken, closing, or disconnected pipe.
        return None
    raise ctypes.WinError(error)


def drain(child, timeout, peek=available_bytes):
    stdout, stderr = bytearray(), bytearray()
    streams = [(child.stdout, stdout), (child.stderr, stderr)]
    deadline = time.monotonic() + timeout
    while True:
        pending = []
        for stream, buffer in streams:
            available = peek(stream)
            if available is None:
                continue
            if available:
                data = os.read(stream.fileno(), min(available, 65536))
                if not data:
                    continue
                buffer.extend(data)
                if len(buffer) > 1024 * 1024:
                    raise ValueError("captured start exceeded the probe's one MiB stream limit")
            pending.append((stream, buffer))
        streams = pending
        code = child.poll()
        if code is not None and not streams:
            return subprocess.CompletedProcess(child.args, code, bytes(stdout), bytes(stderr))
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise subprocess.TimeoutExpired(child.args, timeout, bytes(stdout), bytes(stderr))
        time.sleep(min(0.02, remaining))


def captured_start(arguments, *, env, directory, timeout):
    child = subprocess.Popen(
        arguments, env=env, cwd=directory, stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, creationflags=subprocess.CREATE_NO_WINDOW,
    )
    try:
        # With no competing reader, PeekNamedPipe makes each read bounded.
        # This also detects a detached process retaining either writer after
        # the immediate CLI exited. No communicate() reader thread is joined.
        return drain(child, timeout)
    finally:
        try:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)
        finally:
            child.stdout.close()
            child.stderr.close()
