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

The x64 E1 result covers the pinned Microsoft IddCx sample's INF, DLL and catalog on Windows 11 build 26300.9974. The same signed bytes passed with test signing enabled and with Secure Boot enabled and test signing inactive. Both runs used a valid signer with memory integrity inactive. The first-party E1 experiment uses a separate ARM64 runner. The Rust setup library binds an already staged INF. The first-party x64 signer lifecycle, installer experience, memory-integrity enforcement and expired-signer load and reinstall still need native evidence. [E0 outcomes](../docs/spikes/E0.md) · [Sample signing trial](../tests/spikes/iddcx-x64-signing/README.md) · [First-party experiment](../tests/spikes/display/README.md)

## Device and ownership

Setup stages a verified package, takes the machine setup lock and calls the Rust library in `setup/` to bind the published INF to the exact root instance. Repair checks the existing package and device start state. Fresh registration keeps its SetupAPI device element until installation or rollback completes. An ambiguous registration leaves a record for the installer to inspect.

The control interface GUID is `{75af3b33-656e-4d8b-b70a-2b58b93ebb38}`. The original six versioned controls in `Protocol.h` implement Appendix A. The driver checks user SID, logon authentication ID, WTS session and integrity at request time. A slot belongs to its file object. A lingering slot requires its previous lease and logon identity for recovery, and a successful claim returns a new lease.

After the version handshake, a read-only handle can query `GET_FRAME_STATE`. Each slot reports its current assignment generation and the number of frames IddCx accepted as processed for that assignment. Compare counts only within the same nonzero generation. A zero generation and count indicate that the slot has no observable assignment. The existing `GET_STATE` response is unchanged.

The Rust display client stores lease tokens in a DPAPI-protected journal in each Backstage home. Its CCD manager verifies the owned display against the live topology, accounts for other homes' monitors, and preserves unrelated unsaved display settings. The Windows display experiment exercises the production client and independently observes topology, mode, scale and cleanup. [E2 experiment](../docs/spikes/E2.md) · [Native probe](../tests/spikes/display/README.md)
