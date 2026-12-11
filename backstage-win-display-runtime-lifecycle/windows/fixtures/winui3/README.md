# WinUI 3 fixture

Run in a signed-in Windows 11 24H2 or later test session. Install the
[.NET 11 SDK](https://dotnet.microsoft.com/download/dotnet/11.0) and the
[Visual C++ Redistributable](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist)
for the fixture architecture. NuGet restores the Windows SDK build tools and the
app-local Windows App SDK runtime.

## Unpackaged

Run from this directory in PowerShell. Use `x64` for x64 or `arm64` for ARM64.

```powershell
$arch = 'x64'
dotnet build -c Debug -r "win-$arch" -p:Platform=$arch
dotnet run -c Debug -r "win-$arch" -p:Platform=$arch --no-build
```

The executable for test launchers is
`bin/<platform>/Debug/net11.0-windows10.0.26100.0/win-<arch>/Backstage.WinUIFixture.exe`.
Keep the adjacent files and assets with it.

## Packaged

Enable Windows Developer Mode in the test session. The WinApp build tools
register a loose-layout MSIX and activate its AppUserModelID when you run the
`Packaged` configuration. See [Microsoft's WinUI template documentation](https://github.com/microsoft/WindowsAppSDK/tree/main/dev/Templates/Dotnet#quickstart-a-new-winui-3-app).

```powershell
$arch = 'x64'
dotnet build -c Packaged -r "win-$arch" -p:Platform=$arch
dotnet run -c Packaged -r "win-$arch" -p:Platform=$arch --no-build
Get-StartApps | Where-Object Name -eq 'Backstage WinUI 3 Fixture'
```

Use the returned `AppID` to launch the registered identity during packaged tests.
Remove the registration after closing the fixture with
`Get-AppxPackage -Name Backstage.WinUIFixture | Remove-AppxPackage` before
registering a different architecture of the same package on one machine.

## Controls

The main window is **Backstage WinUI 3 Fixture** in both configurations.
**Increment** changes **Counter** from `Counter: 0` to `Counter: 1` and switches
the upper-left marker from `#EA34B9` to `#24C78F`. Every subsequent increment
toggles the marker again.

**Text** is editable, **Password** is masked, and **Items** contains **Alpha**,
**Beta**, and **Gamma**. The **Fixture** menu and **Open Second Window** button
both open **Second Window**. **Open Dialog** opens **Fixture Dialog**, which has
a **Close** button. **Play Tone** plays a 440 Hz sine wave for 200 ms at 10% peak
amplitude. Playback starts only when the button is invoked.
