@echo off
setlocal
where cl.exe >nul 2>nul
if errorlevel 1 (
    echo Run build.cmd from an EWDK developer command prompt. 1>&2
    exit /b 1
)
pushd "%~dp0"
if errorlevel 1 exit /b 1
if not exist build mkdir build
if errorlevel 1 goto failed
pushd build
if errorlevel 1 goto failed
set "flags=/nologo /std:c++20 /EHsc /W4 /O2 /DUNICODE /D_UNICODE /DNOMINMAX"
cl %flags% ..\pixels.cpp /link d3d11.lib dxgi.lib
if errorlevel 1 goto buildfailed
cl %flags% ..\events.cpp /link user32.lib
if errorlevel 1 goto buildfailed
cl %flags% ..\keys.cpp /link user32.lib
if errorlevel 1 goto buildfailed
cl %flags% ..\audio.cpp /link ole32.lib ksuser.lib mmdevapi.lib
if errorlevel 1 goto buildfailed
popd
popd
exit /b 0

:buildfailed
popd
:failed
popd
exit /b 1
