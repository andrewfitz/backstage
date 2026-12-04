# Windows installer staging

This is the inner Inno Setup package for Phase 4a. Stage one package per native
architecture from the Windows build's `backstage.exe` and `backstage-tray.exe`.
The setup exits before file installation. Its file table targets the native
`%ProgramFiles%\Backstage` directory and requires the selected native architecture
and Windows build 26100 or later.

With Python 3.11 or later, provide the build version and both SHA-256 digests
from the same trusted build record. The version must match the Windows Cargo
workspace. The exact digests identify the build inputs. The stager checks both
digests and the PE executable headers before writing a fresh staging directory.

```text
python windows/installer/stage.py --arch x64 --version 0.1.0 --product <build-directory> --cli-sha256 <cli-digest> --tray-sha256 <tray-digest> --stage <new-directory>
```

Use `--arch arm64` with the ARM64 build. On a machine that already has Inno
Setup and its preprocessor, compile from the staging directory:

```text
ISCC.exe Backstage.iss
```

The compiler rechecks the staged inputs' hashes. The result lands under
`output\Backstage-staging-<version>-<architecture>.exe` in the staging directory.
Keep it local for build validation.

## Remaining integration

The Rust setup library now journals requested driver changes before touching
the device and commits the verified binding afterward. All ten setup-library
tests passed on ARM64 and x64 Windows with simulated device operations. The
separate machine launch gate passed a two-process contention test on ARM64
build 26100.9974 and AMD64 build 26300.9974. Shared launch leases blocked
exclusive setup, while exclusive setup blocked both types of opener. The test
used a disposable local file.
The installed daemon and launcher still need to use the same protected
machine path and acquire their respective leases.

The launcher must make the machine transaction authoritative for install,
repair, upgrade, and uninstall. It needs a protected machine lock shared with
daemon startup and launch paths, honest cross-session checks, a fixed native
install path guarded against writable or redirected destinations, and
rollback-safe ownership of the machine PATH and setup state. The coordinator
must also validate Windows edition and backend availability, call the driver
and child-session setup paths when eligible, and hand off per-user cleanup to
the invoking user's unelevated process. Driver signing and activation require
the architecture-specific evidence in the build plan. Validate the combined
lifecycle on both architectures before enabling installer execution.
