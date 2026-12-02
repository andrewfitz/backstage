# Native cooperative fixture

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
