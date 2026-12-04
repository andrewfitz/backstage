#!/usr/bin/env python3
"""Stage a guarded Windows app-files package from pinned native binaries."""

import argparse
import hashlib
from pathlib import Path
import re
import struct
import tomllib


ARCHITECTURES = {"x64": (0x8664, "x64os"), "arm64": (0xAA64, "arm64")}
INSTALLER_DIR = Path(__file__).resolve().parent


def validate_executable(data, machine):
    if len(data) < 64 or data[:2] != b"MZ":
        raise ValueError("missing DOS executable header")
    offset = struct.unpack_from("<I", data, 0x3C)[0]
    if offset < 64 or offset + 26 > len(data) or data[offset:offset + 4] != b"PE\0\0":
        raise ValueError("missing PE header")
    actual_machine = struct.unpack_from("<H", data, offset + 4)[0]
    if machine != actual_machine:
        raise ValueError(f"wrong PE machine: expected 0x{machine:04x}, got 0x{actual_machine:04x}")
    optional_size, characteristics, magic = struct.unpack_from("<HHH", data, offset + 20)
    if (optional_size < 112 or offset + 24 + optional_size > len(data)
            or characteristics & 0x2002 != 0x0002 or magic != 0x020B):
        raise ValueError("expected a PE32+ executable")


def read_payload(path, expected_hash, machine):
    if not re.fullmatch(r"[0-9a-f]{64}", expected_hash):
        raise ValueError(f"{path.name}: expected a lowercase SHA-256")
    if not path.is_file() or path.is_symlink():
        raise ValueError(f"{path}: expected a regular payload file")
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != expected_hash:
        raise ValueError(f"{path.name}: SHA-256 does not match the pinned payload")
    try:
        validate_executable(data, machine)
    except ValueError as error:
        raise ValueError(f"{path.name}: {error}") from error
    return data


def stage(args):
    workspace = tomllib.loads((INSTALLER_DIR.parent / "Cargo.toml").read_text(encoding="utf-8"))
    version = workspace["workspace"]["package"]["version"]
    if args.version != version:
        raise ValueError(f"build version {args.version} differs from workspace version {version}")
    if (not re.fullmatch(r"(?:0|[1-9][0-9]{0,4})(?:\.(?:0|[1-9][0-9]{0,4})){2}", version)
            or any(int(component) > 65535 for component in version.split("."))):
        raise ValueError(f"version cannot be represented in Inno Setup metadata: {version}")

    machine, native_arch = ARCHITECTURES[args.arch]
    files = {
        "backstage.exe": read_payload(args.product / "backstage.exe", args.cli_sha256, machine),
        "backstage-tray.exe": read_payload(args.product / "backstage-tray.exe", args.tray_sha256, machine),
        "backstage-stage.exe": read_payload(args.product / "backstage-stage.exe", args.stage_sha256, machine),
        "backstage-install-guard.exe": read_payload(
            args.product / "backstage-install-guard.exe", args.guard_sha256, machine),
    }
    if args.updater_sha256 is not None:
        files["backstage-update.exe"] = read_payload(
            args.product / "backstage-update.exe", args.updater_sha256, machine)
    script = (INSTALLER_DIR / "Backstage.iss.in").read_text(encoding="ascii")
    script = (script.replace("@VERSION@", version)
              .replace("@ARCH@", args.arch)
              .replace("@NATIVE_ARCH@", native_arch)
              .replace("@GUARD_SHA256@", args.guard_sha256)
              .replace("@CLI_SHA256@", args.cli_sha256)
              .replace("@TRAY_SHA256@", args.tray_sha256)
              .replace("@STAGE_SHA256@", args.stage_sha256)
              .replace("@WITH_UPDATER@", "1" if args.updater_sha256 is not None else "0")
              .replace("@UPDATER_SHA256@", args.updater_sha256 or ""))

    # Reserve a fresh directory. The compiler reads these verified copies.
    args.stage.mkdir()
    payload = args.stage / "payload"
    payload.mkdir()
    for name, data in files.items():
        (payload / name).write_bytes(data)
    script_path = args.stage / "Backstage.iss"
    script_path.write_text(script, encoding="ascii")
    return script_path


def package_arguments(description):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--arch", required=True, choices=ARCHITECTURES)
    parser.add_argument("--version", required=True, help="version of the pinned payload build")
    parser.add_argument("--product", required=True, type=Path, help="directory with the app executables")
    parser.add_argument("--cli-sha256", required=True, help="trusted build digest for backstage.exe")
    parser.add_argument("--tray-sha256", required=True, help="trusted build digest for backstage-tray.exe")
    parser.add_argument("--stage-sha256", required=True, help="trusted build digest for backstage-stage.exe")
    parser.add_argument("--guard-sha256", required=True, help="trusted build digest for backstage-install-guard.exe")
    parser.add_argument("--updater-sha256", help="trusted build digest to include backstage-update.exe")
    parser.add_argument("--stage", required=True, type=Path, help="new staging directory")
    return parser


def main():
    parser = package_arguments(__doc__)
    try:
        print(stage(parser.parse_args()))
    except (ValueError, OSError) as error:
        parser.exit(1, f"staging failed: {error}\n")


if __name__ == "__main__":
    main()
