[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('x64', 'ARM64')][string]$Architecture,
    [Parameter(Mandatory)][string]$OutputDirectory
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or $env:EnterpriseWDK -ne 'True' -or $env:Platform -ne $Architecture) {
    throw "Prepare the test bundle in the matching $Architecture EWDK environment."
}
. (Join-Path $PSScriptRoot 'WindowsTestContext.ps1')
. (Join-Path $PSScriptRoot 'EwdkEnvironment.ps1')
$platform = Get-BackstageTestTarget $Architecture
Initialize-EwdkSdk -Architecture $platform.Architecture

$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
if (Test-Path -LiteralPath $output) { throw 'Choose a new bundle directory.' }
$cargo = (Get-Command cargo.exe -CommandType Application | Select-Object -First 1).Source
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$buildRoot = Join-Path $root 'target\unit-test-bundle'
$projects = @(
    @{ Scope = 'workspace'; Manifest = (Join-Path $root 'Cargo.toml'); Targets = @('--workspace', '--lib', '--bins'); Required = 'backstage_ipc' },
    @{ Scope = 'hook'; Manifest = (Join-Path $root 'hook\Cargo.toml'); Targets = @('--lib'); Required = 'backstage_fixture_hook' }
)
$tests = [Collections.Generic.List[object]]::new()

$oldFlags = $env:CARGO_ENCODED_RUSTFLAGS
try {
    # Bundle executables use the static CRT so the guest needs only its inbox Windows DLLs.
    $env:CARGO_ENCODED_RUSTFLAGS = '-C' + [char]0x1F + 'target-feature=+crt-static'
    foreach ($project in $projects) {
        $targetDirectory = Join-Path $buildRoot $project.Scope
        $arguments = @('+stable', 'test', '--locked', '--no-run', '--message-format=json-render-diagnostics',
            '--manifest-path', $project.Manifest, '--target-dir', $targetDirectory, '--target', $platform.Rust) + $project.Targets
        $lines = & $cargo @arguments
        if ($LASTEXITCODE -ne 0) { throw "Cargo could not compile $($project.Scope) unit tests (exit $LASTEXITCODE)." }
        $events = @($lines | ForEach-Object { ConvertFrom-Json -InputObject $_ })
        $finished = @($events | Where-Object { $_.reason -eq 'build-finished' })
        if ($finished.Count -ne 1 -or $finished[0].success -ne $true) { throw 'Missing Cargo build completion evidence.' }

        $binaries = (Resolve-Path -LiteralPath (Join-Path $targetDirectory "$($platform.Rust)\debug")).Path
        $prefix = $binaries + [IO.Path]::DirectorySeparatorChar
        $required = $false
        foreach ($artifact in $events) {
            if ($artifact.reason -ne 'compiler-artifact' -or $artifact.profile.test -ne $true -or -not $artifact.executable) { continue }
            $executable = Get-Item -LiteralPath $artifact.executable
            if (-not $executable.FullName.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -or
                $executable.Name -notmatch '^[a-zA-Z0-9_-]+\.exe$') {
                throw "Cargo reported a test executable outside the selected target: $($executable.FullName)"
            }
            Assert-BackstageTestImage -Path $executable.FullName -Machine $platform.Machine
            $tests.Add(@{ File = "$($project.Scope)/$($executable.Name)"; Source = $executable.FullName; Target = $artifact.target.name })
            if ($artifact.target.name -eq $project.Required) { $required = $true }
        }
        if (-not $required) { throw "Missing $($project.Required) unit test artifact from Cargo." }
    }
} finally { $env:CARGO_ENCODED_RUSTFLAGS = $oldFlags }

$parent = [IO.Path]::GetDirectoryName($output)
[IO.Directory]::CreateDirectory($parent) | Out-Null
$staging = Join-Path $parent ('.backstage-tests-' + [guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($staging) | Out-Null
try {
    foreach ($project in $projects) { [IO.Directory]::CreateDirectory((Join-Path $staging $project.Scope)) | Out-Null }
    $rows = @(foreach ($test in ($tests | Sort-Object File)) {
        $file = Join-Path $staging $test.File
        [IO.File]::Copy($test.Source, $file)
        [ordered]@{ file = $test.File; target = $test.Target; sha256 = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant() }
    })
    $manifest = [ordered]@{
        schema = 1; architecture = $platform.Architecture; target = $platform.Rust
        selection = 'library-and-binary-unit-tests'; token = 'unelevated'; tests = $rows
    }
    $manifestPath = Join-Path $staging 'manifest.json'
    [IO.File]::WriteAllText($manifestPath, ($manifest | ConvertTo-Json -Depth 5), [Text.UTF8Encoding]::new($false))
    $digest = (Get-FileHash -LiteralPath $manifestPath -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.Directory]::Move($staging, $output)
} finally {
    if ([IO.Directory]::Exists($staging)) { [IO.Directory]::Delete($staging, $true) }
}
[ordered]@{ directory = $output; manifestSha256 = $digest; executableCount = $rows.Count } | ConvertTo-Json -Compress
