# Windows senses experiments

Build and run from the dedicated Windows 11 24H2 or later guest, using the
test account's ordinary token. These experiments use the
existing fixtures and independent recorders. They run separately from the
Backstage daemon and produce case evidence for the Windows build plan.

From the checkout root, choose the target for that run and use the native EWDK
Rust launch environment.

```powershell
$manifest = '.\windows\tests\spikes\senses\Cargo.toml'
$target = 'aarch64-pc-windows-msvc'
cargo build --locked --manifest-path $manifest --target $target
$probe = (Resolve-Path ".\windows\tests\spikes\senses\target\$target\debug\senses-probe.exe").Path
$win32 = (Resolve-Path '.\windows\fixtures\win32\out\BackstageWin32Fixture.exe').Path
& $probe list
```

Use `x86_64-pc-windows-msvc` for a native x64 run. The probe accepts an
absolute path to the selected, test-owned fixture, followed by optional
arguments. For Electron, supply the test fixture directory and the plan's
Chromium accessibility and occlusion switches. Use the corresponding fixture
profile printed by `list` for each framework. Probe exit zero signals a
positive mechanism observation, two signals unavailable or unconfirmed
delivery, and one signals harness, setup, or foreground failure. The case
records explain the result.

- [E3 cursor and focus guard](../../../docs/spikes/E3.md)
- [E6 window capture](../../../docs/spikes/E6.md)
- [E7 background input](../../../docs/spikes/E7.md)
- [E8 hardware key delivery](../../../docs/spikes/E8.md)
- [E11 audio and mute](../../../docs/spikes/E11.md)
