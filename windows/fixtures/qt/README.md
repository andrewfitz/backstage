# Qt fixtures

Build and run on Windows 11 with the current Qt 6 MSVC kit for the target architecture. The kit needs Qt Base, Qt Declarative, and Qt Multimedia. Start in the EWDK build environment for the target architecture with CMake, Ninja, and the kit's `bin` directory on PATH. Set `QT_ROOT` to the kit root. [Qt for Windows](https://doc.qt.io/qt-6/windows.html)

From this directory in PowerShell:

```powershell
cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=Release "-DCMAKE_PREFIX_PATH=$env:QT_ROOT"
cmake --build build
cmake --build build --target backstage_qt_quick_qmllint
.\build\backstage_qt_widgets.exe
.\build\backstage_qt_quick.exe
```

Use fresh build directories when switching architectures. For a portable test bundle, copy each executable to its own directory and run `windeployqt` from the matching kit. Pass `--qmldir .` for the Quick executable. [Qt deployment guide](https://doc.qt.io/qt-6/windows-deployment.html)

The main windows are named `Backstage Qt Widgets` and `Backstage Qt Quick`. Both start at `Counter: 0` with a solid `#EA34B9` marker. Press `Increment` to increase the counter and alternate the marker with `#24C78F`. The counter's accessible name is `Counter` and its description includes the current count. Enter text in `Text` and `Password` and select `Alpha`, `Beta`, or `Gamma` in `Items`.

The `Fixture` menu and the main buttons offer `Open Dialog`, `Open Second Window`, and `Play Tone`. The dialog is titled `Fixture Dialog` and closes with `Close Dialog`. The secondary window is titled `Second Window` and closes with `Close Second Window`. The tone plays for 200 ms when requested.
