[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('x64', 'ARM64')]
    [string]$Architecture,
    [switch]$BuildOnly,
    [switch]$Conformance,
    [string]$Python = 'python'
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'This check requires Windows.' }
if ($BuildOnly -and $Conformance) { throw 'Select either BuildOnly or Conformance.' }

function Test-ElevatedSession {
    if (-not ('BackstageBuildTestToken' -as [type])) {
        Add-Type -TypeDefinition @'
using Microsoft.Win32.SafeHandles;
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class BackstageBuildTestToken
{
    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool OpenProcessToken(IntPtr process, uint access, out SafeAccessTokenHandle token);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(SafeAccessTokenHandle token, int informationClass,
        out uint elevation, uint bufferLength, out uint returnedLength);

    public static bool IsElevated()
    {
        const uint tokenQuery = 0x8;
        const int tokenElevation = 20;
        SafeAccessTokenHandle token;
        if (!OpenProcessToken(GetCurrentProcess(), tokenQuery, out token))
            throw new Win32Exception(Marshal.GetLastWin32Error());
        using (token)
        {
            uint elevation, returnedLength;
            if (!GetTokenInformation(token, tokenElevation, out elevation, sizeof(uint), out returnedLength))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            return elevation != 0;
        }
    }
}
'@
    }
    return [BackstageBuildTestToken]::IsElevated()
}

if (-not $BuildOnly -and (Test-ElevatedSession)) {
    throw 'Run Backstage tests from an unelevated Windows PowerShell session. Use -BuildOnly in an elevated session.'
}
if ($env:EnterpriseWDK -eq 'True') {
    . (Join-Path $PSScriptRoot 'EwdkEnvironment.ps1')
    Initialize-EwdkSdk -Architecture $Architecture
}

$windowsRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$repo = (Resolve-Path (Join-Path $windowsRoot '..')).Path
$manifest = Join-Path $windowsRoot 'Cargo.toml'
$targetDirectory = Join-Path $windowsRoot 'target'
$target = if ($Architecture -eq 'ARM64') { 'aarch64-pc-windows-msvc' } else { 'x86_64-pc-windows-msvc' }
$cargo = (Get-Command cargo.exe -CommandType Application | Select-Object -First 1).Source
$rustup = (Get-Command rustup.exe -CommandType Application | Select-Object -First 1).Source

& $rustup toolchain install stable --profile minimal --component rustfmt --target $target
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

& $cargo +stable fmt --manifest-path $manifest --all -- --check
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$workspace = @('--manifest-path', $manifest, '--workspace', '--locked', '--target-dir', $targetDirectory, '--target', $target)
& $cargo +stable build @workspace
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

if (-not $BuildOnly) {
    & $cargo +stable test @workspace
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if ($Conformance) {
    $cli = Join-Path $targetDirectory "$target\debug\backstage.exe"
    if (-not (Test-Path -LiteralPath $cli -PathType Leaf)) {
        throw "Conformance requires a built backstage.exe at $cli."
    }
    $runner = Join-Path $repo 'conformance\run.py'
    $pythonPath = (Get-Command $Python -CommandType Application | Select-Object -First 1).Source
    & $pythonPath $runner $cli --suite offline
    exit $LASTEXITCODE
}
