"""Verify externally pinned identity before local Windows guest tests mutate state."""

from __future__ import annotations

import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import re
import subprocess
from uuid import UUID


def add_identity_arguments(parser):
    parser.add_argument("--expected-computer-name", help="provisioned disposable guest computer name")
    parser.add_argument("--expected-machine-guid", help="provisioned disposable guest MachineGuid")
    parser.add_argument("--expected-mac-address", help="NIC MAC assigned externally to the disposable guest")


def system_powershell(script, *arguments):
    if os.name != "nt":
        raise OSError("Windows PowerShell is required for this live guest operation")
    kernel = ctypes.WinDLL("kernel32.dll", use_last_error=True)
    directory = kernel.GetSystemDirectoryW
    directory.argtypes = (wintypes.LPWSTR, wintypes.UINT)
    directory.restype = wintypes.UINT
    buffer = ctypes.create_unicode_buffer(32768)
    size = directory(buffer, len(buffer))
    if not size:
        raise ctypes.WinError(ctypes.get_last_error())
    if size >= len(buffer):
        raise OSError("Windows system directory path is too long")
    executable = Path(buffer.value) / "WindowsPowerShell" / "v1.0" / "powershell.exe"
    try:
        result = subprocess.run(
            [str(executable), "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "RemoteSigned",
             "-File", str(script), *map(str, arguments)],
            stdin=subprocess.DEVNULL, capture_output=True, timeout=30, check=False,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
    except subprocess.TimeoutExpired as error:
        raise OSError(f"Windows guest helper timed out: {Path(script).name}") from error
    if result.returncode:
        error = result.stderr.decode("utf-8", "replace").strip()
        raise OSError(f"{Path(script).name} exited {result.returncode}: {error}")
    return result.stdout.decode("utf-8-sig").strip()


def _mac(value):
    if not isinstance(value, str) or not re.fullmatch(r"(?:[0-9a-fA-F]{2}[:-]){5}[0-9a-fA-F]{2}", value):
        raise ValueError("expected a six-octet NIC MAC address")
    return value.replace(":", "").replace("-", "").lower()


def verify_identity(args):
    if not (args.expected_computer_name and args.expected_machine_guid and args.expected_mac_address):
        raise ValueError("live guest tests require --expected-computer-name, --expected-machine-guid, and --expected-mac-address")
    name = args.expected_computer_name.strip().casefold()
    guid = UUID(args.expected_machine_guid)
    mac = _mac(args.expected_mac_address)
    if not name or not guid.int or mac in {"000000000000", "ffffffffffff"} or int(mac[:2], 16) & 1:
        raise ValueError("the pinned guest name, MachineGuid and unicast NIC MAC must be valid")

    identity = json.loads(system_powershell(Path(__file__).with_name("GuestIdentity.ps1")))
    if not isinstance(identity, dict) or not isinstance(identity.get("name"), str) or not isinstance(identity.get("macs"), list):
        raise ValueError("the local Windows identity query returned invalid data")
    observed_guid = identity.get("guid")
    if not isinstance(observed_guid, str) or identity["name"].casefold() != name or UUID(observed_guid) != guid:
        raise ValueError("the active Windows computer name or MachineGuid does not match the pinned guest")
    if sum(_mac(value) == mac for value in identity["macs"]) != 1:
        raise ValueError("the pinned disposable-guest MAC must match exactly one local NIC")
