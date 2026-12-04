# Backstage app-files launcher

Build the launcher from the same trusted CLI, tray and guard build inputs used
for the [inner package](README.md). Run this on a Windows build machine with
Inno Setup, the MSVC linker, and the requested Rust target installed.

```text
python windows/installer/compose.py --arch arm64 --version 0.1.0 --product <build-directory> --cli-sha256 <cli-digest> --tray-sha256 <tray-digest> --guard-sha256 <guard-digest> --stage <new-directory>
```

Use `--arch x64` for the x64 package. If `ISCC.exe` is outside PATH, pass
`--iscc <compiler-path>`. The compose command stages the pinned, native
executables, compiles the matching Inno package in that fresh directory, and
embeds the digest-checked package in
`<new-directory>\output\Backstage-0.1.0-arm64.exe` (or the x64 equivalent).
An ordinary workspace build has no embedded Inno package and refuses to run.

On a disposable Windows machine with the package's native architecture,
start from an unelevated interactive session and run the outer executable with
`/APPFILES=1`. Add `/VERYSILENT` for unattended Inno operation or
`/MACHINEPATH=1` to explicitly qualify machine PATH registration. Windows
still displays its normal UAC prompt. The elevated launcher runs the embedded
installer from a fresh protected directory. Successful setup requires both
the process exit and the inner installer's completion marker. The outer exits
with 20 when Backstage is in use, 22 for an unsupported Windows build or
architecture, and 23 when another setup holds the machine guard. Exit 24
means the app files were applied and requested PATH registration needs
a retry. Exit 25 means the outer launcher could not remove its protected
temporary files.

Use the same outer executable with `--cleanup-user` before removing the app
files. The launcher calls the protected installed CLI in the invoking user's
session and checks its exit. The CLI refuses an elevated session and checks
for an idle Backstage home before changing that user's integrations. Then
run the same outer executable with `--uninstall-app-files` and optionally
`/VERYSILENT`. The elevated coordinator invokes the registered protected
uninstaller, waits for its exit and completion marker, and runs the bundled
guard to retire empty machine state. Exit 26 means machine state cleanup
could not be confirmed. Rerun the uninstall command to retry cleanup after
the native uninstall registration is gone. Profile cleanup and machine
uninstall are separate qualification operations.

The outer qualifies app-file install, repair and upgrade. The developer
preview depends on backend, driver, child-session and native lifecycle evidence.
