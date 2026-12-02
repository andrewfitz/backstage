#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$tokens = $null
$errors = $null
$source = Join-Path $PSScriptRoot 'Run-ArmE2Console.ps1'
$ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
foreach ($functionName in 'Read-DoctorLog', 'Read-DoctorSamples') {
    $definition = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $functionName
    }, $false)
    if (-not $definition) { throw "Missing doctor diagnostic function: $functionName." }
    . ([scriptblock]::Create($definition.Extent.Text))
}

$raw = @{
    event = 'e1-doctor-sample'
    data = @{
        phase = 0; trigger = 101; slot = 1; attempt = 1; startedMs = 1715306760142; finishedMs = 1715306760268
        doctorExitCode = 1
        expected = @{ trayPid = 2378; home = 'private'; instanceId = 'ROOT\BACKSTAGEDISPLAY\0000'; interfacePath = 'leased'; consoleSession = 1 }
        matchedCue = @{ phase = 0; trigger = 101; frameNumber = 10; target = 's0_ad1_t1'; filename = 'S0_Ad1_T1_Frame10_1920_1080.jxr'; sha256 = 'a' * 64 }
        doctor = @{ ok = $false; daemon = @{ pid = 2378; driver = @{ frameState = @{ state = 'stalled' }; slots = @(@{ slot = 1 }) } } }
    }
}
$diagnostic = $raw.data.Clone()
foreach ($name in 'startedMs', 'finishedMs', 'doctorExitCode', 'doctor') { $diagnostic.Remove($name) }
$diagnostic.observedMs = 1715306760270
$diagnostic.point = 'after'
$diagnostic.direct = @{ ok = $false; error = 'wire unavailable' }
$direct = @{ event = 'e1-doctor-direct'; data = $diagnostic }
$bad = $raw.data.Clone()
$bad.doctorExitCode = '1'
$missing = @{ event = 'e1-doctor-sample'; data = @{} }

$evidencePath = [IO.Path]::GetTempFileName()
try {
    $first = ConvertTo-Json -InputObject $raw -Depth 25 -Compress
    $last = ConvertTo-Json -InputObject $direct -Depth 25 -Compress
    [IO.File]::WriteAllLines($evidencePath, @($first, '{partial record', $last), [Text.Encoding]::UTF8)
    $log = Read-DoctorLog $evidencePath
    $summary = Read-DoctorSamples $log.records
    if ($log.invalidLines -ne 1 -or $summary.records.Count -ne 2 -or $summary.rejected -or $summary.omitted -or
        $summary.records[0].data.doctor.daemon.driver.frameState.state -ne 'stalled' -or
        $summary.records[1].data.direct.error -ne 'wire unavailable') {
        throw 'Completed raw observations were lost or narrowed after a malformed probe line.'
    }

    $invalid = ConvertTo-Json -InputObject @{ event = 'e1-doctor-sample'; data = $bad } -Depth 25 -Compress | ConvertFrom-Json
    $empty = ConvertTo-Json -InputObject $missing -Compress | ConvertFrom-Json
    $summary = Read-DoctorSamples (@($invalid, $empty) + @(1..17 | ForEach-Object { $log.records[0] }))
    if ($summary.rejected -ne 2 -or $summary.omitted -ne 1 -or $summary.records.Count -ne 16) {
        throw 'Doctor diagnostic record limits or typed validation did not hold.'
    }

    $oversized = $first | ConvertFrom-Json
    $oversized.data.doctor | Add-Member -NotePropertyName padding -NotePropertyValue ('X' * 256KB)
    $summary = Read-DoctorSamples @($oversized, $log.records[0])
    if ($summary.omitted -ne 1 -or $summary.records.Count -ne 1) { throw 'Doctor byte cap did not hold.' }
} finally {
    [IO.File]::Delete($evidencePath)
}
Write-Output 'ARM E1 retains bounded typed doctor and direct observations despite a failed diagnostic log.'
