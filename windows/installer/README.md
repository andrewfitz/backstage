# Backstage app-files qualification package

This package exercises native per-machine install, repair, upgrade, and
uninstall of the Windows app files on Windows 11 build 26100 or later. The
target is the native `%ProgramFiles%\Backstage` directory. The package accepts
only its matching native architecture.

## Stage and compile

Use Python 3.11 or later. Put the native `backstage.exe`, `backstage-tray.exe`,
`backstage-stage.exe`, and `backstage-install-guard.exe` in one directory. Supply
the build version and all four digests from trusted build records. The version must match
`windows/Cargo.toml`. The stager checks each digest and PE machine header
before writing a fresh directory.

```text
python windows/installer/stage.py --arch arm64 --version 0.1.0 --product <build-directory> --cli-sha256 <cli-digest> --tray-sha256 <tray-digest> --stage-sha256 <stage-digest> --guard-sha256 <guard-digest> --stage <new-directory>
```

Add the native `backstage-update.exe` from the same build to the product
directory and pass `--updater-sha256 <updater-digest>` to include it. Supply
its SHA-256 from the same trusted build records. A package staged without the
option uses the three required executables. Setup installs the updater in
the protected app directory for explicit invocation. This package does not
ship WinSparkle or configure a feed or background checks.

Use `--arch x64` with the x64 build. On a Windows machine that already has
Inno Setup and its preprocessor, compile from the staged directory:

```text
ISCC.exe Backstage.iss
```

The compiler checks the staged payload hashes again. The executable is
`output\Backstage-app-files-<version>-<architecture>.exe`. Compilation uses
the same operator workflow for both packages. Native installation requires a
matching Windows machine.

## Qualify on a disposable Windows machine

Run the package with `/APPFILES=1` for the app-files lifecycle. The install
guard must succeed before the installer changes its files or registry
entries. The same guard runs during uninstall. The guard refuses when a
Backstage daemon is active. Close Backstage in every session before retrying.
For the silent qualification, pass `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART`.
Capture the setup log and installed file hashes.

1. Start with an unused native install directory. Check that the package
   without `/APPFILES=1` exits before creating an installation.
2. Install with `/APPFILES=1` and compare the payload digests. Check the
   per-machine installed version and the Apps & features entry.
3. Rerun the same package and confirm it repairs the same installation.
   Compile an independently pinned package with the next workspace version,
   install it, and confirm the earlier package is refused.
4. Before uninstall, verify that the installed daemon blocks repair and
   uninstall without stopping that daemon. After closing it normally, use
   Apps & features to uninstall. Check the app files, version receipt and
   uninstaller registration against the initial snapshot.
5. For a package that includes the updater, compare the installed updater's
   digest to the trusted build record. Repair with the same package. Then
   apply an equal or newer package built without the updater option and
   verify the managed updater is removed. Repeat with the updater included
   and verify generated uninstall removes it. If an updater process prevents
   removal, close it and retry the reported setup or uninstall failure.
6. With an updater-bearing package installed, save the native HKLM app-files
   receipt and temporarily set `UpdaterOwned` to a DWORD value of 0. Verify
   repair, upgrade and uninstall fail before replacing or deleting the updater.
   Repeat using a string value of `1`, then restore the DWORD value of 1 and
   verify uninstall succeeds.

To include machine PATH in the qualification, first snapshot the raw registry
value and its type. Add `/MACHINEPATH=1` to the setup arguments alongside
`/APPFILES=1`. Setup holds both machine leases while it registers PATH after
the app files commit. Exit code 24 means the app files installed and PATH
registration still needs a retry. Uninstall removes an owned PATH entry after
it removes the executables. A PATH removal error leaves the guard and receipt
available for recovery.

With all Backstage sessions closed, use these administrative commands for
standalone qualification and recovery:

```powershell
& "$env:ProgramFiles\Backstage\backstage-install-guard.exe" register-path
& "$env:ProgramFiles\Backstage\backstage-install-guard.exe" remove-path
```

The guard commits the PATH edit and ownership receipt together. Repeat
registration to check idempotence. Confirm that removal restores the raw
baseline, preserves unrelated edits, and leaves a preexisting Backstage
entry unclaimed. The uninstaller retains its guard if it cannot remove an
owned PATH entry. These commands require the guard built with machine PATH
support.

After Inno has exited, the administrative command
`backstage-install-guard.exe prune-empty-install` can retire guard-only
state left by an aborted install or a completed uninstall. Run the pinned
guard from the build staging directory. Cleanup acquires the existing
machine leases and stops if it encounters app or PATH receipts, other
machine data, an active daemon, or a nonempty installation directory.

The qualified scope is the app files and their registration. The product
installer remains gated on Windows edition and backend qualification,
driver and child-session setup, invoking-user cleanup, and the complete
native lifecycle. This package uses no per-user setup step. Invoke the
installed CLI by its full path during the test.

On native ARM64 Windows 11 build 26100.9974, the app-files package passed clean
install, repair, upgrade from 0.1.0 to 0.1.1, and generated uninstall. The 0.1.0
package refused to replace 0.1.1 and preserved all three newer install hashes.
A separate `/MACHINEPATH=1` install and repair added one owned entry, retained
the native `REG_EXPAND_SZ` type and left the invoking user's `PATH` value
untouched. Generated uninstall restored the exact original raw machine value.
The pinned guard removed the two empty lock files and the empty owned
directories after Inno exited. The later outer launcher verified the closed
uninstall receipt during its native ARM64 install, repair, upgrade, and uninstall
cycle. [Native test log](../docs/vm-log.md) · [Outer launcher coverage](LAUNCHER.md)

Native ARM64 and x64 `deb515e` packages exercised the optional updater
under `/APPFILES=1`. The four-file package installed the pinned updater and
its DWORD ownership receipt. Same-version replacement with the three-file
package removed both while retaining the three required executables. On x64,
reapplying the four-file package restored the updater and its receipt.
[Native test log](../docs/vm-log.md)
