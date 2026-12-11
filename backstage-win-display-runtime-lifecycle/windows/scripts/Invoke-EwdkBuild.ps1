[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('x64', 'ARM64')]
    [string]$Architecture,
    [string]$DriverProject
)

$ErrorActionPreference = 'Stop'

function Assert-PeMachine([string]$Path, [uint16]$Machine) {
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        if ($reader.ReadUInt16() -ne 0x5A4D) { throw "Missing DOS header in $Path." }
        $reader.BaseStream.Position = 0x3C
        $reader.BaseStream.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x4550) { throw "Missing PE header in $Path." }
        $actual = $reader.ReadUInt16()
        if ($actual -ne $Machine) {
            throw ('{0} has PE machine 0x{1:X4}; expected 0x{2:X4}. Enter the matching EWDK build environment.' -f $Path, $actual, $Machine)
        }
    } finally {
        $reader.Dispose()
    }
}

if ($env:OS -ne 'Windows_NT') { throw 'The EWDK build probe requires Windows.' }
. (Join-Path $PSScriptRoot 'EwdkEnvironment.ps1')
Initialize-EwdkSdk -Architecture $Architecture

# The EWDK puts its target compiler before the native-host compiler on PATH.
$compiler = (Get-Command cl.exe -CommandType Application | Select-Object -First 1).Source
$rustup = (Get-Command rustup.exe -CommandType Application | Select-Object -First 1).Source
$cargo = (Get-Command cargo.exe -CommandType Application | Select-Object -First 1).Source
if ($Architecture -eq 'ARM64') {
    $target = 'aarch64-pc-windows-msvc'
    $machine = 0xAA64
} else {
    $target = 'x86_64-pc-windows-msvc'
    $machine = 0x8664
}

$windowsRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$sources = Join-Path $windowsRoot 'tests\toolchain'
$output = Join-Path $windowsRoot "test-results\toolchain\$Architecture"
New-Item -Path $output -ItemType Directory -Force | Out-Null
$dll = Join-Path $output 'ToolchainProbe.dll'
$object = Join-Path $output 'ToolchainProbe.obj'
$library = Join-Path $output 'ToolchainProbe.lib'
$cSource = Join-Path $sources 'ToolchainProbe.c'

& $compiler /W4 /WX /LD "/Fo$object" "/Fe$dll" $cSource /link "/IMPLIB:$library"
if ($LASTEXITCODE -ne 0) { throw "MSVC failed with exit code $LASTEXITCODE." }
Assert-PeMachine $dll $machine

& $rustup target add --toolchain stable $target
if ($LASTEXITCODE -ne 0) { throw "rustup failed with exit code $LASTEXITCODE." }
$rustExe = Join-Path $output 'backstage-ewdk-probe.exe'
$rustSource = Join-Path $sources 'smoke.rs'
& $rustup run stable rustc --target $target --edition 2024 -o $rustExe $rustSource
if ($LASTEXITCODE -ne 0) { throw "Rust EWDK link failed with exit code $LASTEXITCODE." }
Assert-PeMachine $rustExe $machine

& $cargo +stable build --manifest-path (Join-Path $windowsRoot 'Cargo.toml') --workspace --locked --target $target
if ($LASTEXITCODE -ne 0) { throw "Cargo failed with exit code $LASTEXITCODE." }

if ($DriverProject) {
    $msbuild = (Get-Command msbuild.exe -CommandType Application | Select-Object -First 1).Source
    $project = (Resolve-Path -LiteralPath $DriverProject).Path
    & $msbuild $project /m /t:Build /p:Configuration=Release "/p:Platform=$Architecture"
    if ($LASTEXITCODE -ne 0) { throw "Driver build failed with exit code $LASTEXITCODE." }
}
