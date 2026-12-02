# Flutter fixture

Build with the current stable Flutter SDK for the Windows host architecture. Flutter's standard Windows command uses `vswhere` to locate a registered Visual Studio installation with the C++ workload and the C++ CMake component. It invokes that installation's CMake executable and Visual Studio generator. An EWDK command prompt supplies a compiler and SDK, but Flutter does not offer a stock command to select that toolchain. [Flutter toolchain discovery](https://github.com/flutter/flutter/blob/stable/packages/flutter_tools/lib/src/windows/visual_studio.dart) · [Flutter Windows build implementation](https://github.com/flutter/flutter/blob/stable/packages/flutter_tools/lib/src/windows/build_windows.dart)

On an EWDK-only test machine, run a fixture built on a separate Windows development machine. The build host can use a compatible standalone Visual Studio Build Tools installation with the C++ build tools workload, C++ CMake tools, a current Windows SDK, and the ARM64 C++ tools on ARM64. Use `flutter doctor -v` to confirm that Flutter recognizes the build host's toolchain. Use a bundle for the architecture under test. [Flutter Windows setup](https://docs.flutter.dev/platform-integration/windows/setup)

From the fixture directory in PowerShell on the build host:

```powershell
.\build.ps1
```

The script generates the Windows runner from the installed Flutter SDK and gives both native windows their fixture titles. The second window uses a separate Flutter engine in the same process. Flutter builds the native host architecture, with output in `build\windows\x64\runner\Release\` or `build\windows\arm64\runner\Release\`. Copy the full release directory to the test machine and launch `backstage_flutter.exe` from it. The engine, plugin DLL and assets stay with the executable. [Flutter Windows builds](https://docs.flutter.dev/platform-integration/windows/building) · [Desktop Multi Window](https://pub.dev/packages/desktop_multi_window)

The main window is titled `Backstage Flutter`. It starts at `Counter: 0` with a solid `#EA34B9` marker. Press `Increment` to increase the counter and alternate the marker with `#24C78F`. Enter text in `Text` and `Password` and select `Alpha`, `Beta`, or `Gamma` in `Items`.

The `Fixture` menu and the main buttons offer `Open Dialog`, `Open Second Window`, and `Play Tone`. The dialog is titled `Fixture Dialog` and closes with `Close Dialog`. The secondary window is titled `Second Window` and is dismissed with `Close Second Window`. The tone plays for 200 ms when requested.
