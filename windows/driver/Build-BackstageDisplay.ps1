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

if (-not $OutputDirectory) { $OutputDirectory = Join-Path $PSScriptRoot '..\target\driver' }
$project = Join-Path $PSScriptRoot 'BackstageDisplay.vcxproj'
$output = [IO.Path]::GetFullPath((Join-Path $OutputDirectory $Architecture))
$raw = Join-Path $output 'build'
$intermediate = Join-Path $output 'obj'
$package = Join-Path $output 'package'
New-Item -ItemType Directory -Path $output,$package -Force | Out-Null
$msbuild = (Get-Command MSBuild.exe -CommandType Application | Select-Object -First 1).Source
& $msbuild $project /nologo /m:1 /nr:false /t:Build /p:Configuration=Release "/p:Platform=$Architecture" `
    "/p:WindowsTargetPlatformVersion=$env:WindowsTargetPlatformVersion" /p:SignMode=Off /p:RunInf2Cat=false `
    "/p:OutDir=$raw/" "/p:IntDir=$intermediate/" "/bl:$output\build.binlog"
if ($LASTEXITCODE -ne 0) { throw "MSBuild returned $LASTEXITCODE." }
foreach ($file in 'BackstageDisplay.dll','BackstageDisplay.inf') {
    Copy-Item -LiteralPath (Join-Path $raw $file) -Destination $package -Force
}

$kit = $env:WindowsSdkDir.Trim('"')
$inf2cat = Join-Path $kit "bin\$env:WindowsTargetPlatformVersion\x86\Inf2Cat.exe"
& $inf2cat "/driver:$package" "/os:10_GE_$Architecture" /uselocaltime
if ($LASTEXITCODE -ne 0) { throw "Inf2Cat returned $LASTEXITCODE." }
$catalog = Join-Path $package 'BackstageDisplay.cat'
if (-not (Test-Path -LiteralPath $catalog -PathType Leaf)) { throw 'Missing driver catalog.' }
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'LICENSE.Microsoft.txt') -Destination $package -Force
Write-Host "Unsigned $Architecture driver package at $package"
