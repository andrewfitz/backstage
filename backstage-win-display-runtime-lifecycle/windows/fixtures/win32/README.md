# Win32 fixture

Build from this directory in a Windows EWDK shell configured for the target
architecture (x64 or ARM64).

```bat
mkdir out
pushd out
cl /nologo /std:c++17 /EHsc /MT /W4 /DUNICODE /D_UNICODE ..\fixture.cpp /Fe:BackstageWin32Fixture.exe /link /SUBSYSTEM:WINDOWS user32.lib gdi32.lib dwmapi.lib shell32.lib ole32.lib uuid.lib winmm.lib
popd
```

Launch `out\BackstageWin32Fixture.exe` in the test desktop. By default it opens
**Backstage Win32 Fixture**. The optional switches can be combined.

| Switch | Behavior |
| --- | --- |
| `--early-splash` | Shows **Fixture Splash** with the pink marker for 150 ms before creating the main window. |
| `--late-second-window` | Opens **Second Window** approximately 800 ms after showing the main window. |
| `--child-fixture` | Starts one copy of the same binary on the inherited desktop. Its main window is **Fixture Child** and it exits after 10 seconds if still open. |

Run `--one-frame-flash` by itself for the pixel recorder's positive control.
The fixture presents a pink marker, waits for a compositor present with
`DwmFlush`, then destroys that window and exits. Use the recorder's compositor
timestamps and `accumulated` field to validate the recorded frame coverage.

The **Increment** button increases the readout from `Counter: 0`. A separate
**Counter** label provides a stable UI Automation name. The upper-left marker is
`#EA34B9` on even counts and `#24C78F` on odd counts. **Text** and **Password**
are editable. **Items** contains **Alpha**, **Beta** and **Gamma**. The
**Fixture** menu repeats **Open Dialog**, **Open Second Window** and **Play Tone**.
Close **Fixture Dialog** with **OK**. **Play Tone** intentionally plays one
200 ms, 440 Hz tone at 10% PCM peak amplitude.
