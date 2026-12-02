function Initialize-EwdkSdk {
    param(
        [Parameter(Mandatory)]
        [ValidateSet('x64', 'ARM64')]
        [string]$Architecture
    )

    $kitPath = ([string]$env:WindowsSdkDir).Trim().Trim('"')
    $version = ([string]$env:WindowsTargetPlatformVersion).Trim().Trim('"').TrimEnd('\', '/')
    if (-not $kitPath -or $version -notmatch '^\d+\.\d+\.\d+\.\d+$') {
        throw 'Run LaunchBuildEnv.cmd for the target architecture. WindowsSdkDir and WindowsTargetPlatformVersion identify the active EWDK SDK.'
    }
    if (-not (Test-Path -LiteralPath $kitPath -PathType Container)) {
        throw "WindowsSdkDir does not name a Windows SDK directory: $kitPath"
    }
    $kit = (Resolve-Path -LiteralPath $kitPath).Path

    $target = $Architecture.ToLowerInvariant()
    $compilerTarget = $env:VSCMD_ARG_TGT_ARCH
    if ($compilerTarget -eq 'amd64') { $compilerTarget = 'x64' }
    if ($compilerTarget -and $compilerTarget -ne $target) {
        throw "The active MSVC environment targets $compilerTarget. Enter the EWDK environment for $Architecture."
    }

    $libRoot = Join-Path $kit "Lib\$version"
    $um = Join-Path $libRoot "um\$target"
    $ucrt = Join-Path $libRoot "ucrt\$target"
    foreach ($library in @((Join-Path $um 'kernel32.Lib'), (Join-Path $ucrt 'ucrt.lib'))) {
        if (-not (Test-Path -LiteralPath $library -PathType Leaf)) {
            throw "The active EWDK SDK $version is missing an $Architecture library: $library"
        }
    }

    $includeRoot = Join-Path $kit "Include\$version"
    $includes = @('ucrt', 'shared', 'um' | ForEach-Object { Join-Path $includeRoot $_ })
    foreach ($directory in $includes) {
        if (-not (Test-Path -LiteralPath $directory -PathType Container)) {
            throw "The active EWDK SDK $version is missing an include directory: $directory"
        }
    }

    # SetupBuildEnv asks VSDevCmd for the MSVC tools with -winsdk=none. Put the active
    # SDK ahead of inherited SDK paths while keeping the selected MSVC paths intact.
    $env:LIB = (@($um, $ucrt) + ($env:LIB -split ';') | Where-Object { $_ } | Select-Object -Unique) -join ';'
    $env:INCLUDE = ($includes + ($env:INCLUDE -split ';') | Where-Object { $_ } | Select-Object -Unique) -join ';'
}
