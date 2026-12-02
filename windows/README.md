# Backstage for Windows

The Rust workspace targets Windows 11 24H2 or later on x64 and ARM64. The Windows build plan is in [the repository research docs](../docs/research/windows-build-plan.md).

Run package checks from this directory.

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
```

Mount Microsoft's [Enterprise WDK](https://learn.microsoft.com/en-us/windows-hardware/drivers/download-the-wdk) and use its `LaunchBuildEnv.cmd` for the target architecture. From each matching environment, run the probe with the corresponding architecture. The probe builds a C DLL and a Rust executable, verifies their PE machine fields, and builds the Rust workspace. `-DriverProject` also builds the selected driver solution or project with MSBuild. The test binaries are under `test-results/toolchain/`.

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\scripts\Invoke-EwdkBuild.ps1 -Architecture ARM64
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\scripts\Invoke-EwdkBuild.ps1 -Architecture x64
```

See [E0](docs/spikes/E0.md) for the signed-in desktop probe, and [E14](docs/spikes/E14.md) for the hosted runner checks.
