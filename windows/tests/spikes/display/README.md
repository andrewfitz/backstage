# Backstage display experiments

This standalone Rust workspace contains the E2 lease and layout probe and the
read-only native observation command for E4. The Python E4 checker reads
recorded evidence on any host. See [E2](../../../docs/spikes/E2.md) and
[E4](../../../docs/spikes/E4.md) for the live prerequisites and interpretation.

From this directory, in the EWDK environment, build the executable for the
native architecture of the dedicated Windows test guest.

```powershell
cargo build --locked --target aarch64-pc-windows-msvc
cargo build --locked --target x86_64-pc-windows-msvc
```

The source and synthetic checks can also run on a host with the Windows Rust
targets installed.

```text
cargo fmt --check
cargo clippy --locked --target aarch64-pc-windows-msvc --all-targets -- -D warnings
cargo clippy --locked --target x86_64-pc-windows-msvc --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -v
```

Supply the full Backstage control interface path, root devnode instance ID and
control interface class GUID from the installed test package. The client resolves
the supplied path with SetupAPI and verifies the instance and GUID before
opening it. It uses the fixed request and response sizes from Appendix A and
requires a version-1 handshake on each handle. The runner maps slot numbers
1 through 8 to state array entries 0 through 7.

```powershell
& $probe inspect $devicePath $instanceId $interfaceGuid
& $probe e2 $guestName $machineGuid $guestMac $devicePath $instanceId $interfaceGuid 1 1920 1080 100
if ($LASTEXITCODE -ne 0) { throw "Display probe failed with exit code $LASTEXITCODE" }
```

`inspect` opens the pinned interface for read access and independently records
the console session, active CCD topology and driver state. A Windows query
failure is a structured error in the observation. The command emits one JSON
line, timestamped in milliseconds since boot. The E4 checker requires
successful pinned driver observations and handles inaccessible CCD data
explicitly during a remote transition.

`e2` requires the guest computer name, MachineGuid and MAC address. It verifies
the native process architecture and the ordinary token on the unlocked local
console. It holds a console-level experiment lock and expects all eight slots
to be free at startup. It emits JSON lines and returns a failing exit code
when any required lifecycle, placement or cleanup check fails. The initial
owner hands its lease to the orchestrator over a private pipe.

The setup and production-client probes use the same guest pins. On the elevated
side, first stage the verified test package and prepare an administrator-owned
run directory. `node-create` creates the fixed product node, checks its bound
OEM INF and start state, then repeats installation to verify idempotent repair.
`node-remove` checks the run's ownership record before removing the node.
An unconfirmed registration retains a pending record for inspection.

With an administrator-owned run directory, `node-preflight` can report the
exact root inventory and journal presence before staging. It does not acquire
the setup lock, change PnP state, or require an interactive desktop.

```powershell
& $probe node-preflight $guestName $machineGuid $guestMac $protectedRunDirectory
& $probe node-create $guestName $machineGuid $guestMac $protectedRunDirectory $publishedInf
& $probe node-remove $guestName $machineGuid $guestMac $protectedRunDirectory $publishedInf
```

Between creation and removal, run the following in the ordinary signed-in
console session. `discover` resolves the active Backstage PnP interface and
reports the arguments used by the independent E2 collector. `production-e2`
checks the production client's private per-home leases, compares live CCD/GDI
dimensions and effective monitor scale with the request, and verifies physical
layout restoration. Give it a private, writable directory for its test homes.

```powershell
& $probe discover $guestName $machineGuid $guestMac
& $probe production-e2 $guestName $machineGuid $guestMac $devicePath $instanceId $interfaceGuid 1 1920 1080 100 $privateHome
```

## ARM64 trial

The host assembles a flat ZIP containing `Invoke-ArmE2.ps1`,
`Run-ArmE2Console.ps1`, `IddSample.Native.cs`, the native
`backstage-display-probe.exe` and `control-contract.exe`, and the unsigned
`BackstageDisplay.inf` and `BackstageDisplay.dll`. Build the executables from
verified sources and record the ZIP's SHA-256 on the host. Read separate tool
hashes for `signtool.exe` and `Inf2Cat.exe` from the matching EWDK image.

Supply the host's copy of `Start-ArmE2Verified.ps1` through the pinned guest
connection with the ZIP path and hash, a fresh `Backstage-E2-<name>` child of
native Program Files, the read-only EWDK root and version, both tool hashes
and the guest's three pins. The disposable guest must already have test
signing enabled and an unlocked, signed-in medium-integrity console.

The bootstrap checks its inputs before staging them in an administrator-owned
directory. The runner captures the original active and saved display layouts,
signs and tests the trial package, then checks the restored layouts. A timeout
with uncertain console-process exit retains the task, device and package.
Use the protected `result.json` in the run directory to identify outstanding
resources and the last verified phase.

### First-party E1 frames

Build the ARM64 display probe with the `e1-frames` feature and pack it with
the current worker scripts and `IddSample.Native.cs`. Use the same seven ZIP
entries, pinned unsigned driver package and EWDK hashes. Pass `-FirstPartyE1`
to the trusted bootstrap to select the two-frame trial. It shares the E2
installer, task and driver lifetime. A console with one direct display and a
guest with no existing IddCx capture settings are required.

The medium-integrity console paints two cues on one leased Backstage display.
The elevated installer accepts the two pinned trigger requests in order and
writes the IddCx capture settings. The worker verifies the matching frame dumps,
and records their target, sequence and SHA-256. The protected report includes
the two frame records and the cleanup evidence. Raw frames stay in the private
capture directory until the run verifies process-tree exit and removes its
devnode, capture settings and dumps. If recovery is required, the protected
report identifies any remaining configuration and files.

### First-party E1 on x64 stock boot policy

Build `backstage-display-probe.exe` with `e1-frames`, the driver and
`control-contract.exe` for AMD64. Add the following six entries to the same
flat seven-entry archive.

| Archive entries | Source |
| --- | --- |
| `Install-BackstageDisplayX64.ps1`, `Test-BackstageDisplayX64Package.ps1` | `windows/driver` |
| `WindowsTestContext.ps1` | `windows/scripts` |
| `IddSample.Trust.ps1`, `IddSample.CertificateStore.cs` | `windows/tests/spikes/iddcx-x64-signing` |
| `backstage-driver-setup-local.exe` | AMD64 build of `windows/driver/setup` |

From elevated native Windows PowerShell on the unlocked x64 console in the
pinned disposable guest, run the trusted `Start-ArmE2Verified.ps1` with
`-X64FirstPartyE1` and the same archive, hardware and EWDK pins. The guest must
already have Secure Boot enabled and TESTSIGN inactive. Use the console
profile for the installer signing operation. The cue worker runs on the
medium-integrity console.

The stock QEMU Q35 guest's original VGA output may report CCD connector
technology `OTHER`. The trial accepts that single active output only when
its default monitor and live PCI adapter identify the emulated VGA path with
the inbox `display.inf` and `BasicDisplay` service.

When using a sealed staged EWDK instead of mounted media, provide
`-X64ToolManifestSha256` and point `-KitRoot` at the protected tool directory
containing `x64/SignTool.exe` and `x86/Inf2Cat.exe`. The directory must include
`BUNDLE-SHA256SUMS`, with one lowercase SHA-256, two spaces and a
forward-slash relative path per file. Pin the manifest separately from the two
individual tool hashes.

The runner arms diagnostic capture before the stock installer starts the
exact device. It requires two independently decoded IddCx frame dumps that
match fresh, distinct test patterns on the same leased target. A successful
protected `result.json` records both frames, the exact package binding,
lease and topology restoration, package and signer removal, diagnostic
cleanup and stock boot policy before and after the exercise. If process exit
or driver cleanup cannot be verified, the report points to the protected
signing journal and records recovery as required.

The exact Q35 inbox VGA path reported as `OTHER` requires an independent
read-only native CCD, GDI and PnP witness. Include its normalized
`q35-console-proof.json` as a flat archive entry and pass the independently
calculated `-X64Q35ProofSha256`. The record contains `adapterInstance`,
`monitorPath`, `gdiName`, numeric `targetId`, `pathOutputTechnology`,
`nameOutputTechnology`, and `driverInf`. The probe rechecks the pinned
original primary monitor and requires Windows to extend the leased monitor
onto a separate non-primary desktop region while preserving the active and
saved original paths. The experiment does not change the guest layout to
make a failed extension pass.

The Q35 proof keeps one fresh lease handle through both frames and release.
It uses the driver's zero-linger default because there is no ownership
handoff. Its result covers frame delivery on that owned display. The normal
daemon lease acquisition and restart handoff use the production linger path.

The pinned Q35 route gives the unelevated PowerShell worker 120 seconds to
finish cold startup and report readiness. Paint and frame replies retain the
20-second wait. The probe revalidates the lease during both waits. Its JSON
log records worker start and readiness separately, and its stderr records
the worker's startup steps and any early process exit.

For a separate default-home lease smoke, add `-X64Q35LeaseOnly` alongside
`-X64FirstPartyE1` and the same independently pinned Q35 proof. This mode
opens slot 1 with the normal daemon lease client and its existing request
deadlines. It records acquisition start and result, verifies owned mode,
closes the handle, observes the positive 15-second linger window, and checks
natural expiry, all slots free, and exact active and saved topology restoration.
It performs no paint, input, or IddCx capture and does not attempt a reclaim.

For one diagnostic lease-only run, build the probe with `e1-linger-trace`.
The ordinary three-second transport deadline and cancellation path still
apply. After teardown, the probe's stderr contains a single
`e1-set-linger-timing` JSON record for slot 1 and the 15-second request.
Markers use one monotonic microsecond clock. Their values record the
enqueue or wait budget in milliseconds, the wait result, HRESULT values
with zero for success, the completion wait flag, or whether the worker
completed or published successfully. Compare enqueue, worker entry, I/O
submission and return, overlapped wait and result, and caller receipt or
timeout. A trace may end before a blocked worker finishes draining.

### First-party E1 with Windows doctor

Pass both `-FirstPartyE1` and `-FirstPartyE1Doctor`. Add the ARM64 `backstage.exe`
and `backstage-tray.exe` from the sealed `99e0d9b` client build as the only two
additional ZIP entries. The trusted bootstrap verifies their independent SHA-256
pins before creating the protected inputs. Build the display probe with
`e1-doctor` and use a driver package with the optional frame telemetry query.

The medium-integrity console keeps each proven cue repainting while the private
doctor observer measures the same leased slot. Both observations must share one
swap-chain generation and show advancing frame work. The doctor counter and
diagnostic JXR captures provide separate measurements. The protected report
records the cue and doctor evidence and requires the observer process to join
and its private task to be absent before reporting success.
