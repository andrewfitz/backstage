#!/usr/bin/env python3
"""Build the native Backstage app-files launcher around a freshly compiled package."""

import hashlib
import os
import subprocess

from stage import ARCHITECTURES, INSTALLER_DIR, package_arguments, stage, validate_executable


RUST_TARGETS = {"arm64": "aarch64-pc-windows-msvc", "x64": "x86_64-pc-windows-msvc"}


def compose(args):
    script = stage(args).resolve(strict=True)
    iscc = str(args.iscc)
    if os.path.dirname(iscc):
        iscc = os.path.abspath(iscc)
    subprocess.run([iscc, script.name], cwd=script.parent, check=True)

    target = RUST_TARGETS[args.arch]
    output = script.parent / "output"
    inner = output / f"Backstage-app-files-{args.version}-{args.arch}.exe"
    if not inner.is_file() or inner.is_symlink():
        raise ValueError("Inno Setup did not produce the expected package")
    digest = hashlib.sha256(inner.read_bytes()).hexdigest()
    cargo_target = script.parent / "launcher-build"
    subprocess.run(
        [
            "cargo", "build", "--locked", "--release",
            "--manifest-path", str(INSTALLER_DIR.parent / "Cargo.toml"),
            "--target", target,
            "--target-dir", str(cargo_target),
            "-p", "backstage-installer",
        ],
        cwd=INSTALLER_DIR,
        env={
            **os.environ,
            "BACKSTAGE_INNO_DIR": str(output),
            "BACKSTAGE_INNO_SHA256": digest,
            "BACKSTAGE_GUARD_PATH": str(script.parent / "payload" / "backstage-install-guard.exe"),
            "BACKSTAGE_GUARD_SHA256": args.guard_sha256,
        },
        check=True,
    )
    launcher = cargo_target / target / "release" / "backstage-installer.exe"
    data = launcher.read_bytes()
    validate_executable(data, ARCHITECTURES[args.arch][0])
    final_path = output / f"Backstage-{args.version}-{args.arch}.exe"
    with final_path.open("xb") as destination:
        destination.write(data)
    return final_path


def main():
    parser = package_arguments(__doc__)
    parser.add_argument("--iscc", default="ISCC.exe", help="Inno Setup compiler")
    try:
        print(compose(parser.parse_args()))
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"composition failed: {error}\n")


if __name__ == "__main__":
    main()
