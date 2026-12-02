[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$SourceArchive,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [ValidateSet('Both', 'ARM64', 'x64')][string]$Platform = 'Both'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$revision = '39e0588ea6fed6b58ae127f3ffed33c9ef7d0b98'

if ($env:EnterpriseWDK -ne 'True' -or $env:BuildLab -notmatch '\.28000\.(\d+)$' -or [int]$Matches[1] -lt 3231) {
    throw 'Run from the 26H2 EWDK build environment (28000.3231 or newer within build 28000).'
}
$msbuild = (Get-Command MSBuild.exe -CommandType Application | Select-Object -First 1).Source
# Some EWDK launch environments include a trailing slash or quotes in WindowsSdkDir.
if (-not $env:WindowsSdkDir) { throw 'Run from the EWDK build environment.' }
$kit = (Resolve-Path -LiteralPath $env:WindowsSdkDir.Trim('"')).Path
$versions = @(Get-ChildItem -LiteralPath (Join-Path $kit 'Include') -Directory |
    Where-Object { $_.Name -match '^10\.0\.28000\.\d+$' -and
        (Test-Path -LiteralPath (Join-Path $_.FullName 'um\Windows.h')) } |
    Sort-Object { [version]$_.Name } -Descending)
if (-not $versions.Count) { throw "The EWDK must contain the 28000 SDK under $kit." }
$version = $versions[0].Name
Write-Host "EWDK build $env:BuildLab, kit $version at $kit, MSBuild at $msbuild"

$archive = (Resolve-Path -LiteralPath $SourceArchive).Path
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
if (Test-Path -LiteralPath $output) { throw "Choose a new build directory: $output" }
New-Item -ItemType Directory -Path $output | Out-Null
$source = Join-Path $output 'source'
Expand-Archive -LiteralPath $archive -DestinationPath $source

$expected = @{}
foreach ($line in Get-Content -LiteralPath (Join-Path $PSScriptRoot 'microsoft-source.sha256')) {
    if ($line -cnotmatch '^([0-9a-f]{64})  ([a-zA-Z0-9./_-]+)$') { throw 'Invalid source manifest.' }
    $expected.Add($Matches[2], $Matches[1])
}
$files = @(Get-ChildItem -LiteralPath $source -File -Recurse -Force)
if ($files.Count -ne $expected.Count) { throw "Expected the stock Microsoft source archive at $revision." }
foreach ($file in $files) {
    $relativePath = $file.FullName.Substring($source.Length + 1).Replace('\', '/')
    if (-not $expected.ContainsKey($relativePath) -or
        (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash -ne $expected[$relativePath]) {
        throw "Unexpected bytes in source archive at $relativePath."
    }
}

# The pinned sample calls AvRevertMmThreadCharacteristics even when MMCSS registration failed.
$driverSource = Join-Path $source 'video\IndirectDisplay\IddSampleDriver\Driver.cpp'
$encoding = [Text.Encoding]::ASCII
$driverText = [IO.File]::ReadAllText($driverSource, $encoding)
$original = "`r`n    AvRevertMmThreadCharacteristics(AvTaskHandle);`r`n"
$replacement = "`r`n    if (AvTaskHandle)`r`n    {`r`n        AvRevertMmThreadCharacteristics(AvTaskHandle);`r`n    }`r`n"
$first = $driverText.IndexOf($original, [StringComparison]::Ordinal)
if ($first -lt 0 -or $first -ne $driverText.LastIndexOf($original, [StringComparison]::Ordinal)) {
    throw 'The pinned AvRevertMmThreadCharacteristics call did not occur exactly once.'
}
[IO.File]::WriteAllText($driverSource, $driverText.Replace($original, $replacement), $encoding)

$solution = Join-Path $source 'video\IndirectDisplay\IddSampleDriver.sln'
$platforms = if ($Platform -eq 'Both') { 'ARM64', 'x64' } else { $Platform }
foreach ($target in $platforms) {
    $buildLog = Join-Path $output "msbuild-$target.binlog"
    & $msbuild $solution /t:Build /nologo /m /nr:false /p:Configuration=Release "/p:Platform=$target" `
        "/p:WindowsTargetPlatformVersion=$version" /p:SignMode=Off /p:Inf2CatUseLocalTime=true "/bl:$buildLog"
    if ($LASTEXITCODE -ne 0) { throw "$target sample build failed. See $buildLog." }

    $solutionOutput = Join-Path (Split-Path $solution) "$target\Release"
    $packages = @(Get-ChildItem -LiteralPath $solutionOutput -Recurse -Filter 'IddSampleDriver.inf' |
        Where-Object { Test-Path -LiteralPath (Join-Path $_.DirectoryName 'IddSampleDriver.dll') })
    if (-not $packages.Count) { throw "Could not locate $target driver package under $solutionOutput." }
    $package = $packages | Sort-Object { Test-Path -LiteralPath (Join-Path $_.DirectoryName 'IddSampleDriver.cat') } -Descending |
        Select-Object -First 1
    $targetOutput = Join-Path $output $target
    New-Item -ItemType Directory -Path $targetOutput | Out-Null
    foreach ($name in 'IddSampleDriver.inf', 'IddSampleDriver.dll', 'IddSampleDriver.cat') {
        $file = Join-Path $package.DirectoryName $name
        if (Test-Path -LiteralPath $file) { Copy-Item -LiteralPath $file -Destination $targetOutput }
    }
    Copy-Item -LiteralPath (Join-Path $source 'LICENSE') -Destination (Join-Path $targetOutput 'LICENSE.Microsoft.txt')
    [ordered]@{
        revision = $revision
        sourcePatch = 'Guard AvRevertMmThreadCharacteristics after failed MMCSS registration'
        platform = $target
        kitBuild = $env:BuildLab
        kitVersion = $version
        kitRoot = $kit
        infSha256 = (Get-FileHash -LiteralPath (Join-Path $targetOutput 'IddSampleDriver.inf')).Hash
        dllSha256 = (Get-FileHash -LiteralPath (Join-Path $targetOutput 'IddSampleDriver.dll')).Hash
    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $targetOutput 'package.json') -Encoding UTF8
    Write-Host "$target Microsoft sample package: $targetOutput"
}
