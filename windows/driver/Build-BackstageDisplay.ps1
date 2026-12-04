[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('ARM64','x64')][string]$Architecture,
    [string]$OutputDirectory
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($env:EnterpriseWDK -ne 'True' -or -not $env:WindowsTargetPlatformVersion) {
    throw 'Run in the EWDK build environment.'
}
if ($env:Platform -ne $Architecture) { throw "Expected the $Architecture build environment." }

. (Join-Path $PSScriptRoot '..\scripts\WindowsTestContext.ps1')
$target = Get-BackstageTestTarget $Architecture
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $PSScriptRoot '..\target\driver' }
$project = Join-Path $PSScriptRoot 'BackstageDisplay.vcxproj'
$output = [IO.Path]::GetFullPath((Join-Path $OutputDirectory $Architecture))
$raw = Join-Path $output 'build'
$intermediate = Join-Path $output 'obj'
$package = Join-Path $output 'package'
New-Item -ItemType Directory -Path $output -Force | Out-Null
$lock = [IO.File]::Open((Join-Path $output '.build.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
$nonce = [guid]::NewGuid().ToString('N')
$staging = Join-Path $output "package-new-$nonce"
$previous = Join-Path $output "package-previous-$nonce"
try {
    $msbuild = (Get-Command MSBuild.exe -CommandType Application | Select-Object -First 1).Source
    & $msbuild $project /nologo /m:1 /nr:false /t:Build /p:Configuration=Release "/p:Platform=$Architecture" `
        "/p:WindowsTargetPlatformVersion=$env:WindowsTargetPlatformVersion" /p:SignMode=Off /p:RunInf2Cat=false `
        "/p:OutDir=$raw/" "/p:IntDir=$intermediate/" "/bl:$output\build.binlog"
    if ($LASTEXITCODE -ne 0) { throw "MSBuild returned $LASTEXITCODE." }
    New-Item -ItemType Directory -Path $staging | Out-Null
    foreach ($file in 'BackstageDisplay.dll','BackstageDisplay.inf') {
        Copy-Item -LiteralPath (Join-Path $raw $file) -Destination $staging
    }
    Assert-BackstageTestImage -Path (Join-Path $staging 'BackstageDisplay.dll') -Machine $target.Machine -Dll

    $kit = $env:WindowsSdkDir.Trim('"')
    $inf2cat = Join-Path $kit "bin\$env:WindowsTargetPlatformVersion\x86\Inf2Cat.exe"
    & $inf2cat "/driver:$staging" "/os:10_GE_$Architecture" /uselocaltime
    if ($LASTEXITCODE -ne 0) { throw "Inf2Cat returned $LASTEXITCODE." }
    if (-not (Test-Path -LiteralPath (Join-Path $staging 'BackstageDisplay.cat') -PathType Leaf)) {
        throw 'Missing driver catalog.'
    }
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'LICENSE.Microsoft.txt') -Destination $staging

    $replacing = [IO.Directory]::Exists($package)
    if ($replacing) { [IO.Directory]::Move($package, $previous) }
    try {
        [IO.Directory]::Move($staging, $package)
    } catch {
        if ($replacing) { [IO.Directory]::Move($previous, $package) }
        throw
    }
    if ($replacing) { Remove-Item -LiteralPath $previous -Recurse -Force }
} finally {
    try {
        if ([IO.Directory]::Exists($staging)) { Remove-Item -LiteralPath $staging -Recurse -Force }
    } finally { $lock.Dispose() }
}
Write-Host "Unsigned $Architecture driver package at $package"
