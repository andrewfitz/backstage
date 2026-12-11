# Windows test fixtures

Build and run these in a dedicated Windows 11 test guest. Each fixture has its own build and run instructions.

| Framework | Fixture |
| --- | --- |
| Native Win32 | [Win32](win32/README.md), including a one-frame-flash control and early splash, late window, and child-process variants |
| WPF | [WPF](wpf/README.md) |
| WinUI 3 | [Packaged and unpackaged WinUI 3](winui3/README.md) |
| Electron | [Electron](electron/README.md) |
| Qt | [Qt Widgets and Qt Quick](qt/README.md) |
| Flutter | [Flutter](flutter/README.md) |

**Increment** advances **Counter** and switches the upper-left marker from `#EA34B9` to `#24C78F`. **Text** and **Password** accept input, and **Items** contains **Alpha**, **Beta**, and **Gamma**. Use **Fixture**, **Open Dialog**, or **Open Second Window** to exercise auxiliary UI. **Play Tone** requests a 440 Hz tone. Start the [independent recorders](../tests/recorders/README.md) before the operation under test to observe what reaches the guest's user outputs.

Run the shared live suite once per applicable mode after building Backstage and the fixture. For example, from the repository root in the ARM64 guest with the Win32 fixture built:

```powershell
$backstage = '.\windows\target\aarch64-pc-windows-msvc\debug\backstage.exe'
$fixture = '.\windows\fixtures\win32\out\BackstageWin32Fixture.exe'
python conformance\run.py $backstage --suite live --mode display --fixture $fixture
python conformance\run.py $backstage --suite live --mode isolated --fixture $fixture
```

Use `--fixture-arg` for launch arguments such as the Electron fixture directory. For packaged WinUI, use its registered AppUserModelID with `--fixture-target` in isolated mode. The [conformance guide](../../conformance/README.md) describes the suite and supported overrides.

The separate [E0 WinForms probe](../docs/spikes/E0.md) checks signed-in desktop dispatch, UI Automation, and capture without needing a Backstage binary.
