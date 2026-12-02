[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('x64', 'ARM64')]
    [string]$Architecture,
    [switch]$BuildOnly,
    [switch]$BuildDriver,
    [string]$DriverOutputDirectory,
    [switch]$Conformance,
    [string]$Python = 'python'
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'This check requires Windows.' }
if ($BuildOnly -and $Conformance) { throw 'Select either BuildOnly or Conformance.' }
if ($DriverOutputDirectory -and -not $BuildDriver) { throw 'DriverOutputDirectory requires BuildDriver.' }

. (Join-Path $PSScriptRoot 'WindowsTestContext.ps1')
$platform = Get-BackstageTestTarget $Architecture
$Architecture = $platform.Architecture
if (-not $BuildOnly -and (Test-ElevatedSession)) {
    throw 'Run Backstage tests from an unelevated Windows PowerShell session. Use -BuildOnly in an elevated session.'
}
if ($BuildDriver -and ($env:EnterpriseWDK -ne 'True' -or $env:Platform -ne $Architecture)) {
    throw "BuildDriver requires the matching $Architecture EWDK environment."
}
if ($env:EnterpriseWDK -eq 'True') {
    . (Join-Path $PSScriptRoot 'EwdkEnvironment.ps1')
    Initialize-EwdkSdk -Architecture $Architecture
}

$windowsRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$repo = (Resolve-Path (Join-Path $windowsRoot '..')).Path
$targetDirectory = Join-Path $windowsRoot 'target'
$target = $platform.Rust
$cargo = (Get-Command cargo.exe -CommandType Application | Select-Object -First 1).Source
$rustup = (Get-Command rustup.exe -CommandType Application | Select-Object -First 1).Source

& $rustup toolchain install stable --profile minimal --component rustfmt --target $target
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$projects = @(
    @{ Manifest = (Join-Path $windowsRoot 'Cargo.toml'); Output = $targetDirectory },
    @{ Manifest = (Join-Path $windowsRoot 'hook\Cargo.toml'); Output = (Join-Path $targetDirectory 'hook') }
)
foreach ($project in $projects) {
    & $cargo +stable fmt --manifest-path $project.Manifest --all -- --check
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    $workspace = @('--manifest-path', $project.Manifest, '--workspace', '--locked', '--target-dir', $project.Output, '--target', $target)
    & $cargo +stable build @workspace
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    if (-not $BuildOnly) {
        & $cargo +stable test @workspace
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
}

if ($BuildDriver) {
    if (-not $DriverOutputDirectory) { $DriverOutputDirectory = Join-Path $targetDirectory 'driver' }
    $output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($DriverOutputDirectory)
    $build = Join-Path $windowsRoot 'driver\Build-BackstageDisplay.ps1'
    & $build -Architecture $Architecture -OutputDirectory $output
    $package = Join-Path $output "$Architecture\package"
    Assert-BackstageTestImage -Path (Join-Path $package 'BackstageDisplay.dll') -Machine $platform.Machine -Dll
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
