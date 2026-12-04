# Backstage Display

Backstage Display is a UMDF 2 indirect display driver for Windows 11 build 26100 and later. Its root instance, `ROOT\BACKSTAGEDISPLAY\0000`, hosts one adapter and up to eight monitors. Slot numbers run from 1 through 8. Each slot has a stable container ID and EDID serial. A worker acknowledges D3D frames on the assigned render adapter and releases the surfaces unread.

## Build

Run the following from the repository root inside the EWDK environment for the selected target. Use a separate matching environment for x64.

```powershell
.\windows\driver\Build-BackstageDisplay.ps1 -Architecture ARM64
.\windows\driver\Build-BackstageDisplay.ps1 -Architecture x64
```

Each run compiles the C++ driver with code analysis, validates the DLL architecture and builds a Windows 11 24H2 catalog. A successful build publishes the unsigned DLL, INF, catalog and Microsoft sample license under `windows\target\driver\<architecture>\package`. Catalog generation uses only the current INF and DLL. If a rebuild fails before publication, that path can still hold the previous successful package. Use a fresh output directory when sealing one build's bytes. The build log is beside the package directory. [Microsoft Inf2Cat reference](https://learn.microsoft.com/en-us/windows-hardware/drivers/devtest/inf2cat)

## Native x64 evidence

The pinned Microsoft IddCx sample's INF, DLL and catalog passed with test signing enabled and with Secure Boot enabled and test signing inactive on Windows 11 build 26300.9974. Both sample runs used a valid signer with memory integrity inactive. [E0 outcomes](../docs/spikes/E0.md) · [Sample signing trial](../tests/spikes/iddcx-x64-signing/README.md)

The first-party AMD64 package also signed, verified catalog membership, installed and started on build 26300.9974 with Secure Boot on and test signing off. The first interactive run bound the device but produced a validity interval of 32 hours, 9 minutes and 57 seconds. The corrected runner's public DER independently verified both requested UTC endpoints and a duration of exactly 86,400 seconds. PnP inspection confirmed the exact started root and owned OEM package. A separate medium-integrity observer on the active console opened the exact device interface for read only, verified the driver ABI and display snapshot, and reported all eight slots free. After removal, independent inspection found no trial device, OEM package, signer trust, or scheduled task and verified the same boot policy. [VM log](../docs/vm-log.md)

On the same build and stock boot policy, the first-party driver delivered frames 40 and 42 from one exact leased non-primary monitor. The medium-integrity fixture used one fresh zero-linger lease and two separately triggered IddCx captures. Independent pixel decoding matched the two distinct painted cues and the frame hashes differed. The cue worker reported readiness after 26.547 seconds. The workers joined, all eight slots returned to free, and both original display topologies were restored. Independent readback confirmed removal of the trial device, OEM package, signer trust, tasks, and capture settings and verified the original boot policy. [VM log](../docs/vm-log.md) · [First-party frame experiment](../tests/spikes/display/README.md)

On the same stock x64 build, a separate instrumented lease-only fixture used
the normal default-home client to acquire slot 1 and verify its owned mode.
The full acquisition took 11.666 seconds. Its `SET_LINGER(1, 15)` request
completed on the worker 4.521 ms after enqueue and reached the caller after
5.180 ms. The overlapped wait signaled and completion succeeded. The fixture
closed the owner handle, measured 14,969 ms of linger remaining 33 ms later,
and observed natural expiry after 15.330 seconds. All eight slots returned to
free and both original display layouts were restored. Independent postflight
verified that the workers joined, the trial device, driver package, signer and
task were removed, and the stock boot policy was preserved. [VM log](../docs/vm-log.md) · [Lease-only experiment](../tests/spikes/display/README.md)

Earlier native fixture runs timed out on `SET_LINGER`. Their cause remains
unverified. A packaged daemon launch and lease reclaim across a restart still
need native evidence, as do memory-integrity enforcement and loading or
reinstalling with an expired signer. [VM log](../docs/vm-log.md)

Before a first-party x64 staging trial, verify the signed package in the disposable native x64 Windows guest. Use the protected package directory and x64 SignTool from the trusted local EWDK. Obtain the signed file hashes and the SHA-256 of the signer's public DER certificate from the sealed signing record. Obtain the SignTool hash from the verified kit. For a disconnected trial, keep Windows trust verification on the guest's existing local trust state.

```powershell
.\windows\driver\Test-BackstageDisplayX64Package.ps1 `
    -PackageDirectory $package -SignToolPath $signTool `
    -InfSha256 $signedInfHash -DllSha256 $signedDllHash -CatalogSha256 $signedCatalogHash `
    -SignToolSha256 $kitSignToolHash -SignerSha256 $publicCertificateHash |
    ConvertTo-Json
```

The verifier checks the sealed bytes, AMD64 package identity, current validity and exact signer of both signatures, the signer's presence in LocalMachine Root and TrustedPublisher, and explicit INF and DLL membership in the named catalog. It uses Windows Authenticode trust and performs no enrollment or installation. Collect the active boot-policy readback, exact device binding, frame exercise and cleanup separately for a stock-policy native receipt. [Microsoft catalog verification procedure](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/verifying-the-test-signature)

### Local x64 setup validation

Build the bridge from the same checkout using the Windows toolchain.

```powershell
cargo build --locked --manifest-path windows/Cargo.toml -p backstage-driver-setup --bin backstage-driver-setup-local --release --target x86_64-pc-windows-msvc
```

Run `Install-BackstageDisplayX64.ps1` from elevated native Windows PowerShell in the disposable x64 guest with Secure Boot on and TESTSIGN inactive. Use the signed-in interactive test profile for the key operation. Certificate enrollment from the separate SSH service session returned `0x80090010` before signing. Use a fixed, installer-owned machine directory directly under native Program Files or ProgramData and a new operation UUID. The runner verifies Administrators ownership and a protected DACL with inheritable full control for System and Administrators and optional read and execute access for Builtin Users. Provide the unsigned EWDK-built first-party INF and DLL and independently pinned hashes, and supply the trusted local EWDK SignTool and Inf2Cat paths and hashes. The source kit also needs the shared PowerShell context and the x64 E1 certificate-store helper. Keep all inputs and their ancestors protected.

```powershell
$operation = @{
    MachineDirectory = $protectedMachineDirectory; OperationId = $operationId
    Bridge = $bridge; BridgeSha256 = $bridgeHash
}
$inputs = @{
    PackageDirectory = $unsignedPackage; InfSha256 = $unsignedInfHash; DllSha256 = $unsignedDllHash
    SignTool = $signTool; SignToolSha256 = $signToolHash; Inf2Cat = $inf2Cat; Inf2CatSha256 = $inf2CatHash
}
.\windows\driver\Install-BackstageDisplayX64.ps1 -Mode Install @operation @inputs
```

The script signs the DLL using a fresh non-exportable key and one-day code-signing certificate, regenerates and signs the catalog, exports the public signer and deletes the private key before public trust or staging. The installer records signing and staging evidence separately from the Rust device journal. It preserves the exact previous package and trust while SetupAPI applies the update. On success, it verifies that the new committed binding has started before removing the previous owned package and signer. On a failed upgrade, the script removes the new package and trust only after the previous binding is verified. Run `Resume` with the same `$operation` after a required reboot or an interruption during retirement. Use `Rollback` for a failed, uncommitted install. Run `Remove` with the same operation to remove the exact completed install, staged package and public trust. If ownership is ambiguous, preserve the journals and inspect the recorded state before making further changes.

Before signing, the runner reads the exported public certificate and checks both UTC endpoints against the requested whole-second window of exactly 24 hours. If either endpoint falls in a repeated local clock hour or the exported window differs, it stops and cleans up the signing key.

This source route is for validating the driver lifecycle. It requires the updated native bridge and accepts one prior, unambiguous local signing journal for upgrade or repair. Older trials with multiple previously retained packages require reconciliation before another install. Product installer integration, native repair and upgrade, memory-integrity enforcement, and expired-signer behavior remain open. [Microsoft SetupCopyOEMInf behavior](https://learn.microsoft.com/en-us/windows/win32/api/setupapi/nf-setupapi-setupcopyoeminfa)

## Device and ownership

Setup stages a verified package, takes the machine setup lock and calls the Rust library in `setup/` to bind the published INF to the exact root instance. Repair checks the existing package and device start state. Fresh registration keeps its SetupAPI device element until installation or rollback completes. An ambiguous registration leaves a record for the installer to inspect.

The control interface GUID is `{75af3b33-656e-4d8b-b70a-2b58b93ebb38}`. The original six versioned controls in `Protocol.h` implement Appendix A. The driver checks user SID, logon authentication ID, WTS session and integrity at request time. A slot belongs to its file object. A lingering slot requires its previous lease and logon identity for recovery, and a successful claim returns a new lease.

After the version handshake, a read-only handle can query `GET_FRAME_STATE`. Each slot reports its current assignment generation and the number of frames IddCx accepted as processed for that assignment. Compare counts only within the same nonzero generation. A zero generation and count indicate that the slot has no observable assignment. The existing `GET_STATE` response is unchanged.

The Rust display client stores lease tokens in a DPAPI-protected journal in each Backstage home. Its CCD manager verifies the owned display against the live topology, accounts for other homes' monitors, and preserves unrelated unsaved display settings. The Windows display experiment exercises the production client and independently observes topology, mode, scale and cleanup. [E2 experiment](../docs/spikes/E2.md) · [Native probe](../tests/spikes/display/README.md)
