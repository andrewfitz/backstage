# WPF fixture

From this directory on Windows, use the .NET 10 SDK. Publish for the test
architecture, then launch the executable from the publish directory on the
test desktop.

```powershell
dotnet publish -c Release -r win-x64 --self-contained true
dotnet publish -c Release -r win-arm64 --self-contained true
```

The executable is `BackstageWpfFixture.exe` under
`bin\Release\net10.0-windows\<rid>\publish`.

In **Backstage WPF Fixture**, **Increment** increases the readout from
`Counter: 0`. A separate **Counter** label provides a stable UI Automation name.
The upper-left marker is `#EA34B9` on even counts and `#24C78F` on odd counts.
**Text** and **Password** are editable. **Items** contains **Alpha**, **Beta**
and **Gamma**. The **Fixture** menu repeats **Open Dialog**, **Open Second Window**
and **Play Tone**. Close **Fixture Dialog** with **OK**. **Play Tone**
intentionally plays one 200 ms, 440 Hz tone at 10% PCM peak amplitude.
