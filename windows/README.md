# Backstage for Windows

The Rust workspace targets Windows 11 24H2 or later on x64 and ARM64. The Windows build plan is in [the repository research docs](../docs/research/windows-build-plan.md).

The Windows CLI supports offline help, hook decisions, and agent configuration. On stock x64 Windows, the installed CLI and tray passed startup, `status`, and `doctor` checks. Hidden GUI launch remains unavailable in the packaged tray. The display path reports the unqualified cursor and focus guard. The isolated path requires Windows child sessions and a verified session from an owned viewer. Automatic launch reports both prerequisites when both paths are blocked. [Native test log](docs/vm-log.md) · [Display guard](docs/spikes/E3.md) · [Isolated stage](crates/backstage-stage/README.md)

The stock x64 driver trial matched two distinct IddCx frames from an owned display. A separate default-home trial acquired the normal driver lease, observed its 15-second handoff expire, and verified that the original display layouts returned. Native x64 and ARM64 app-files tests covered installation, repair, upgrade, uninstall, and optional updater staging with a test key. [Display trials](docs/spikes/E0.md) · [Installer and updater results](installer/LAUNCHER.md)

In the native ARM64 audio trial, a WASAPI session notification woke the production guard. On a discard-only endpoint, the marker-bounded recording detected no fixture tone during the mute trial and detected the tone in the restored control. The result covers that fixture and endpoint. [E11 audio results](docs/spikes/E11.md)

Run the portable Rust workspace checks from this directory.

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
cargo fmt --manifest-path hook/Cargo.toml --all -- --check
cargo test --manifest-path hook/Cargo.toml --locked
```

Mount Microsoft's [Enterprise WDK](https://learn.microsoft.com/en-us/windows-hardware/drivers/download-the-wdk) and use its `LaunchBuildEnv.cmd` for the target architecture. From each matching environment, run the probe with the corresponding architecture. The probe builds a C DLL and a Rust executable, verifies their PE machine fields, and builds the Rust workspace. `-DriverProject` also builds the selected driver solution or project with MSBuild. The test binaries are under `test-results/toolchain/`.

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\scripts\Invoke-EwdkBuild.ps1 -Architecture ARM64
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\scripts\Invoke-EwdkBuild.ps1 -Architecture x64
```

Run formatting, builds and unit tests in a medium-integrity PowerShell session on the signed-in Windows console with the matching EWDK environment. Use `-BuildOnly` from an elevated session or when the host cannot run the target's executables.

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\scripts\Test-Backstage.ps1 -Architecture ARM64
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\scripts\Test-Backstage.ps1 -Architecture x64
```

This validates both the product workspace and the independent cooperative hook workspace. The ordinary test run uses Cargo's default ignored-test selection. Add `-BuildDriver` to build the unsigned production display package using the matching EWDK environment. The default package path is `target/driver/<architecture>/package`. Use `-DriverOutputDirectory` to choose the parent of the architecture directory.

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\scripts\Test-Backstage.ps1 `
    -Architecture ARM64 -BuildOnly -BuildDriver -DriverOutputDirectory .\test-results\driver
```

The native IPC roundtrip and cancellation tests require an unelevated token. Run the separate elevated-server refusal test explicitly in an elevated test guest. For ARM64, use:

```powershell
. .\scripts\EwdkEnvironment.ps1
Initialize-EwdkSdk -Architecture ARM64
cargo +stable test --locked --target aarch64-pc-windows-msvc -p backstage-ipc windows::tests::refuses_elevated_server -- --ignored --exact
```

For offline conformance, install `../conformance/requirements.txt` into a Python environment and add `-Conformance`. Use `-Python` with that environment's Python executable if it differs from the one on `PATH`. See the [shared conformance guide](../conformance/README.md) for live suites.

### Run prebuilt unit tests in a guest

Prepare the bundle on the build machine in the target's EWDK environment with the Rust target already installed. For the native x64 guest:

```powershell
$bundle = .\scripts\New-BackstageTestBundle.ps1 -Architecture x64 `
    -OutputDirectory .\test-results\unit-x64 | ConvertFrom-Json
$bundle.manifestSha256
```

Copy the bundle directory, `Invoke-BackstageTestBundle.ps1`, and its sibling `WindowsTestContext.ps1` from the trusted checkout to the guest. Keep the manifest hash from the preparation output. In an unelevated PowerShell session on native x64 Windows, run:

```powershell
.\Invoke-BackstageTestBundle.ps1 -Architecture x64 -BundleDirectory .\unit-x64 `
    -ExpectedManifestSha256 'HASH-FROM-PREPARATION' -ResultFile .\unit-x64-result.json
```

The bundle contains product library and binary unit-test executables and cooperative hook library tests. The builder enables the static C runtime and selects executables from Cargo's test artifact records. The invoker verifies the pinned manifest, target architecture, token elevation, and every executable's PE machine and SHA-256 before running tests. It reports each executable's exit code. The guest uses PowerShell and the Windows inbox libraries. Cargo integration tests, doctests, offline conformance, and interactive hook trials use their own entry points.

Use [E0](docs/spikes/E0.md) for the signed-in desktop probe and [E14](docs/spikes/E14.md) for the local environment inventory.

The [fixture and recorder guide](fixtures/README.md) covers the apps used by the live suites and independent checks on the guest's user outputs.
