# Backstage app-files launcher

Build the launcher from the same trusted CLI, tray, stage, and guard build inputs used
for the [inner package](README.md). Run this on a Windows build machine with
Inno Setup, the MSVC linker, and the requested Rust target installed.

```text
python windows/installer/compose.py --arch arm64 --version 0.1.0 --product <build-directory> --cli-sha256 <cli-digest> --tray-sha256 <tray-digest> --stage-sha256 <stage-digest> --guard-sha256 <guard-digest> --stage <new-directory>
```

Add `--updater-sha256 <updater-digest>` to compose a package that includes
the native, pinned `backstage-update.exe`. The launcher uses the same staged
payload as the inner installer.

Use `--arch x64` for the x64 package. If `ISCC.exe` is outside PATH, pass
`--iscc <compiler-path>`. The compose command stages the pinned, native
executables, compiles the matching Inno package in that fresh directory, and
embeds the digest-checked package in
`<new-directory>\output\Backstage-0.1.0-arm64.exe` (or the x64 equivalent).
The launcher embeds its Cargo package version as the PE file and product
version in a standard Windows `VERSIONINFO` resource. This matches the
Inno package version and is required by the signed update verifier.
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
uninstaller, waits for the launcher to exit, and verifies the completion
marker in the closed log from Inno's temporary second phase. Close any
uninstall dialogs while waiting. Windows sharing conflicts on the log are
retried for up to two minutes. The coordinator then runs the bundled
guard to retire empty machine state. Exit 27 means the closed receipt
could not be verified. Backstage keeps the protected scratch directory in
that case. Exit 26 means machine state cleanup
could not be confirmed. Rerun the uninstall command to retry cleanup after
the native uninstall registration is gone. Profile cleanup and machine
uninstall are separate qualification operations.

The machine guard and scratch cleanup retry temporary contention for up to
ten seconds each. Missing or contradictory receipt markers fail verification.

The outer qualifies app-file install, repair and upgrade. The developer
preview depends on backend, driver, child-session and native lifecycle evidence.

The corrected AMD64 outer completed a native Windows 11 26300.9974
machine-phase install and same-package repair with `/APPFILES=1 /MACHINEPATH=1`,
followed by generated uninstall. All four protected installed executable
hashes matched the staged inputs, and repair preserved the single owned
PATH entry and exact installation receipts.
Uninstall waited for Inno's closed receipt and restored the original raw
machine `PATH` and registry snapshot. Independent inspection confirmed no
product files, state, registration, or temporary setup directory remained.
In a separate AMD64 upgrade run, the native updater staged the 0.1.1 outer
signed with the local test key. The installer upgraded all four executables
from that file. Running the 0.1.0 outer against 0.1.1 refused the downgrade
and preserved the newer files and registration. Generated uninstall restored
the baseline. The updater's production key also rejected the test manifest.

The ARM64 outer also completed install, same-version repair, upgrade from
0.1.0 to 0.1.1, and generated uninstall on Windows 11 build 26100.9974.
All four operations exited zero. The installed executable hashes matched each
version, and the final machine and user PATH values matched the baseline.
Both machine-phase tests started elevated. Interactive UAC handoff still
needs native coverage. [VM log](../docs/vm-log.md)

The `deb515e` outer launchers completed native `/APPFILES=1` cycles with
both package variants. On ARM64, same-package repair retained the verified
updater and its ownership receipt. On x64, replacing the four-file package
with the three-file package and then restoring the four-file package
preserved the single owned machine PATH entry throughout. Guarded uninstall
restored the original machine PATH and registry baseline on both
architectures. On x64 the independent signed-out postflight also confirmed the original
PATH value type and the absence of app files, state, and setup scratch.
[Native test log](../docs/vm-log.md)
