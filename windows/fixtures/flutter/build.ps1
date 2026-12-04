$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    if (-not (Test-Path 'windows/runner/main.cpp')) {
        $scaffold = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
        try {
            flutter create --platforms=windows --project-name=backstage_flutter --no-pub --empty $scaffold
            if ($LASTEXITCODE -ne 0) { throw 'Flutter could not generate the Windows runner.' }
            Copy-Item -LiteralPath (Join-Path $scaffold 'windows') -Destination $PSScriptRoot -Recurse
        } finally {
            if (Test-Path -LiteralPath $scaffold) {
                [IO.Directory]::Delete($scaffold, $true)
            }
        }
    }

    $mainPath = Join-Path $PSScriptRoot 'windows/runner/main.cpp'
    $main = [IO.File]::ReadAllText($mainPath)
    if (-not $main.Contains('L"Backstage Flutter"')) {
        $expected = 'L"backstage_flutter"'
        if (-not $main.Contains($expected)) { throw 'The Flutter runner title template has changed.' }
        $main = $main.Replace($expected, 'L"Backstage Flutter"')
        $main = $main.Replace('Win32Window::Size size(1280, 720);', 'Win32Window::Size size(560, 620);')
        [IO.File]::WriteAllText($mainPath, $main)
    }

    $windowPath = Join-Path $PSScriptRoot 'windows/runner/flutter_window.cpp'
    $window = [IO.File]::ReadAllText($windowPath)
    if (-not $window.Contains('DesktopMultiWindowSetWindowCreatedCallback')) {
        $include = '#include "flutter/generated_plugin_registrant.h"'
        $registration = '  RegisterPlugins(flutter_controller_->engine());'
        $parenting = '  SetChildContent(flutter_controller_->view()->GetNativeWindow());'
        if (-not $window.Contains($include) -or -not $window.Contains($registration) -or
            -not $window.Contains($parenting)) {
            throw 'The Flutter runner plugin registration template has changed.'
        }

        $callback = @'
  DesktopMultiWindowSetWindowCreatedCallback([](void* controller) {
    auto* secondary = static_cast<flutter::FlutterViewController*>(controller);
    HWND window = ::GetAncestor(secondary->view()->GetNativeWindow(), GA_ROOT);
    ::SetWindowTextW(window, L"Second Window");
  });
'@
        $window = $window.Replace($include, "$include`n#include `"desktop_multi_window/desktop_multi_window_plugin.h`"")
        # The plugin resolves the native root window when it registers.
        $window = $window.Replace("$registration`r`n", '').Replace("$registration`n", '')
        $window = $window.Replace($parenting, "$parenting`n$registration`n$callback")
    }

    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'owned_yield.h') -Destination (Split-Path $windowPath) -Force
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '../foreground_delegation.h') -Destination (Split-Path $windowPath) -Force
    if (-not $window.Contains('backstage_fixture::ArmYield')) {
        $include = '#include "flutter_window.h"'
        $startup = '    this->Show();'
        $message = '  // Give Flutter, including plugins, an opportunity to handle window messages.'
        foreach ($anchor in @($include, $startup, $message)) {
            if ([regex]::Matches($window, [regex]::Escape($anchor)).Count -ne 1) {
                throw 'The Flutter runner window template has changed.'
            }
        }
        $window = $window.Replace($include, ($include + [Environment]::NewLine + '#include "owned_yield.h"'))
        $window = $window.Replace($startup, ($startup + [Environment]::NewLine + '    backstage_fixture::ArmYield(GetHandle());'))
        $window = $window.Replace($message, ('  if (backstage_fixture::HandleYield(hwnd, message, wparam)) return 0;' + [Environment]::NewLine + $message))
    }
    [IO.File]::WriteAllText($windowPath, $window)

    flutter build windows --release
    if ($LASTEXITCODE -ne 0) { throw 'Flutter could not build the fixture.' }
} finally {
    Pop-Location
}
