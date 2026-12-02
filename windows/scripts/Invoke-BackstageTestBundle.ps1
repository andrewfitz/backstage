[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'ARM64')][string]$Architecture,
    [Parameter(Mandatory)][string]$BundleDirectory,
    [Parameter(Mandatory)][ValidatePattern('^[a-fA-F0-9]{64}$')][string]$ExpectedManifestSha256,
    [string]$ResultFile
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'Run the bundle on Windows.' }
. (Join-Path $PSScriptRoot 'WindowsTestContext.ps1')
$platform = Get-BackstageTestTarget $Architecture
if ((Get-NativeTestMachine) -ne $platform.Machine) { throw "Run the bundle on native $($platform.Architecture) Windows." }
if (Test-ElevatedSession) { throw 'Run Backstage tests from an unelevated Windows PowerShell session.' }

$directory = (Resolve-Path -LiteralPath $BundleDirectory).Path
$manifestPath = Join-Path $directory 'manifest.json'
$digest = (Get-FileHash -LiteralPath $manifestPath -Algorithm SHA256).Hash.ToLowerInvariant()
if ($digest -ne $ExpectedManifestSha256) { throw 'Bundle manifest SHA-256 does not match the preparation result.' }
$manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
if ($manifest.schema -ne 1 -or $manifest.architecture -cne $platform.Architecture -or $manifest.target -cne $platform.Rust -or
    $manifest.selection -cne 'library-and-binary-unit-tests' -or $manifest.token -cne 'unelevated') {
    throw 'Bundle manifest does not match the requested Windows unit tests.'
}

$seen = @{}
$verified = @(foreach ($test in $manifest.tests) {
    if ($test.file -cnotmatch '^(workspace|hook)/[a-zA-Z0-9_-]+\.exe$' -or $test.sha256 -cnotmatch '^[a-f0-9]{64}$' -or
        $test.target -notmatch '^[a-zA-Z0-9_-]+$' -or $seen.ContainsKey($test.file)) {
        throw 'Invalid or duplicate test executable in the bundle manifest.'
    }
    $seen[$test.file] = $true
    $executable = Join-Path $directory $test.file
    $hash = (Get-FileHash -LiteralPath $executable -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($hash -cne $test.sha256) { throw "Bundle executable SHA-256 does not match: $($test.file)" }
    Assert-BackstageTestImage -Path $executable -Machine $platform.Machine
    [ordered]@{ File = $test.file; Path = $executable; Target = $test.target; Sha256 = $hash }
})
if (-not ($verified | Where-Object { $_.File.StartsWith('workspace/') -and $_.Target -ceq 'backstage_ipc' }) -or
    -not ($verified | Where-Object { $_.File.StartsWith('hook/') -and $_.Target -ceq 'backstage_fixture_hook' })) {
    throw 'The bundle is missing core or cooperative hook unit tests.'
}

$output = if ($ResultFile) { $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ResultFile) } else { $null }
if ($output -and ((Test-Path -LiteralPath $output) -or -not (Test-Path -LiteralPath (Split-Path -Parent $output) -PathType Container))) {
    throw 'Choose a new result file in an existing directory.'
}

$results = @(foreach ($test in $verified) {
    Write-Host "Running $($test.File)"
    $result = [ordered]@{ file = $test.File; target = $test.Target; sha256 = $test.Sha256; exitCode = $null }
    try {
        & $test.Path --test-threads=1 --color never | Out-Host
        $result.exitCode = $LASTEXITCODE
    } catch {
        $result.executionError = $_.Exception.Message
        Write-Host "Could not run $($test.File): $($result.executionError)"
    }
    $result
})
$failed = @($results | Where-Object { $null -eq $_.exitCode -or $_.exitCode -ne 0 })
$evidence = [ordered]@{
    schema = 1; architecture = $platform.Architecture; target = $platform.Rust
    manifestSha256 = $digest; elevated = $false; ok = ($failed.Count -eq 0); tests = $results
}
$json = $evidence | ConvertTo-Json -Depth 5
if ($output) {
    $stream = [IO.File]::Open($output, [IO.FileMode]::CreateNew)
    try {
        $bytes = [Text.UTF8Encoding]::new($false).GetBytes($json + [Environment]::NewLine)
        $stream.Write($bytes, 0, $bytes.Length)
    } finally { $stream.Dispose() }
}
Write-Output $json
if ($failed.Count) { exit 1 }
