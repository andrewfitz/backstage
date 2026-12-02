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
