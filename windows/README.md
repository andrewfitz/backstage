# Backstage for Windows

The Rust workspace targets Windows 11 24H2 or later on x64 and ARM64. The Windows build plan is in [the repository research docs](../docs/research/windows-build-plan.md).

Run the portable Rust workspace checks from this directory.

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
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

The native IPC roundtrip and cancellation tests require an unelevated token. Run the separate elevated-server refusal test explicitly in an elevated test guest. For ARM64, use:

```powershell
. .\scripts\EwdkEnvironment.ps1
Initialize-EwdkSdk -Architecture ARM64
cargo +stable test --locked --target aarch64-pc-windows-msvc -p backstage-ipc windows::tests::refuses_elevated_server -- --ignored --exact
```

For offline conformance, install `../conformance/requirements.txt` into a Python environment and add `-Conformance`. Use `-Python` with that environment's Python executable if it differs from the one on `PATH`. See the [shared conformance guide](../conformance/README.md) for live suites.

Use [E0](docs/spikes/E0.md) for the signed-in desktop probe and [E14](docs/spikes/E14.md) for the local environment inventory.

The [fixture and recorder guide](fixtures/README.md) covers the apps used by the live suites and independent checks on the guest's user outputs.
