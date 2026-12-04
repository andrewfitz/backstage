# Native cooperative fixture

## Protected ARM64 prerequisite

On the dedicated recovery clone, stage the sealed ARM64 kit in a fresh
`Backstage-WS5-<run>` directory under native Program Files. Keep all stage
members administrator-owned with read/execute access for the exact console
account. Supply a separately writable fresh result path. Use an interactive,
limited scheduled task with hidden PowerShell, a bounded deadline, and joined
exit. Pin the stage's external manifest digest and the guest's name,
MachineGuid and MAC.

```powershell
$arguments = @{
    Mode = 'PrimaryRefusal'
    Computer = $guestName
    MachineGuid = $machineGuid
    Mac = $guestMacHex
    ManifestSha256 = $pinnedManifestDigest
    ResultDirectory = $freshEvidenceDirectory
}
& $runner @arguments
```

Pass `-Mac` as twelve hexadecimal digits, `-ManifestSha256` from the sealed
kit, and `-ResultDirectory` under the approved evidence parent. The
primary-only test observes the hidden Win32 fixture with no hook, then requires
an opted-in fixture on exact primary bounds to fail before `Ready`.
The protected ARM64 console passed this test. The fixture and its limited
scheduled task exited zero, the controller removed the task, and active and
saved layouts matched their starting state. Independent checks found no
Backstage display device or staged package before or after the test.

`LeasedLifecycle` requires a separately held, exact protected test lease and
`-ExpectedLeaseBounds` as x, y, width, height. It runs the full hidden fixture
lifecycle on that existing monitor and records the original active and saved
topology before and after.

The operator leaves the driver, Windows policy, and production display
admission alone. This is cooperative ARM64 fixture evidence. The production
E9 visibility measurements, E10 Explorer observations, and E13 ABI/child
matrix remain separate experiments.

## Build from source

Run from the `windows/hook` directory on a disposable Windows desktop guest
using a native x64 or ARM64 Rust toolchain, a standard user, and at least one
nonprimary monitor large enough for a 320 × 220 pixel window. The test enumerates
the existing monitors. It creates hidden windows and makes no changes to the
display configuration.

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked --lib --example fixture
Copy-Item target/debug/backstage_fixture_hook.dll target/debug/examples/backstage_fixture_hook.dll
cargo test --locked --test native_fixture -- --ignored --nocapture
```

Use an EWDK build shell for the architecture under test. The static CRT flag
keeps these fixtures independent of an installed MSVC redistributable.

### Cooperative ABI fixture matrix

For x86 on x64 or ARM64, x64 on ARM64, and ARM64EC on ARM64, build the
standalone hook crate with the explicit `abi-fixture-matrix` feature. Use the
matching EWDK libraries and Microsoft linker for ARM64EC. The final ARM64EC
image carries an x64 COFF machine field; the test also checks the PE load
configuration for ARM64EC metadata. Keep each target's test controller,
fixture, and sibling DLL together.

```powershell
$target = 'i686-pc-windows-msvc'  # or arm64ec-pc-windows-msvc on ARM64
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked --release --target $target --features abi-fixture-matrix --lib --example fixture
Copy-Item "target/$target/release/backstage_fixture_hook.dll" "target/$target/release/examples/backstage_fixture_hook.dll"
cargo test --locked --release --target $target --features abi-fixture-matrix --test native_fixture --no-run
```

Run only the exact sealed test executable in the disposable medium-integrity
console. The `cooperative_refuses_primary_only` test needs one primary monitor.
The `cooperative_startup` test requires a separately held test lease on an
exact nonprimary monitor. Use `--ignored --exact <test> --nocapture` and keep
the output and joined exit code. These tests record the cooperating fixture's
same-ABI lifecycle; the production launcher's admission and E13 parent/child
matrix still require their own evidence.

The controller launches only the Cargo-built `fixture.exe` beside the staged
DLL. It verifies the image and machine while the fixture is suspended and in its
own kill-on-close job. It passes the opt-in channel and a separate observation
pipe via an explicit handle list. The fixture uses `FixtureHook` on the thread
that creates its window.

The controller checks baseline placement without opt-in, same-process sibling
DLL loading, first-window placement on the secondary monitor, and styles with
both taskbar policies. It correlates `Ready` and `Released` to each request and
uses performance counters to verify their ordering around the first window.
It checks style restoration on release, rejection of invalid versions, process
identities, machines, and nonexact monitor bounds, and job cleanup after a
readiness timeout.

The launch crate also exercises the fixture through Backstage's own suspended
launch and handover code. Use the same disposable desktop and staged native
fixture. The test creates its own temporary project and opt-in, sends the
normal protocol, and captures fixture output through standard logging.

```powershell
$env:BACKSTAGE_E13_FIXTURE_EXE = (Resolve-Path target/debug/examples/fixture.exe).Path
cargo test --manifest-path ../Cargo.toml --locked -p backstage-launch native_fixture_runs_through_launcher_ready_and_release -- --ignored
```
