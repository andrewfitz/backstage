#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$tokens = $null
$parseErrors = $null
$source = Join-Path $PSScriptRoot 'Read-E3PilotEvidence.ps1'
$ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count) { throw ($parseErrors -join [Environment]::NewLine) }
foreach ($functionName in 'Read-Json', 'Get-CopyoutSha256', 'Write-GuardedEvidence') {
    $definition = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $functionName
    }, $false)
    if (-not $definition) { throw "Missing guarded copyout function $functionName." }
    . ([scriptblock]::Create($definition.Extent.Text))
}

$prefix = 'console\E3Cursor\'
$OperatorNonce = 'b' * 32
$chunkBytes = 256KB
$readiness = @{ operatorNonce = $OperatorNonce; port = 54233; signature = 'd' * 64
    identity = @{ phase = 'guarded'; trials = 10000; runNonce = 'a' * 32 } }
$raw = @{}
$streams = @{}
foreach ($name in 'loopback-wire.jsonl', 'control.jsonl', 'observer.jsonl', 'events.jsonl', 'sink.jsonl',
    'control.stderr.txt', 'observer.stderr.txt', 'events.stderr.txt', 'sink.stderr.txt') {
    $content = ''
    $records = $null
    if ($name.EndsWith('.jsonl')) { $content = "{}\n{}\n"; $records = 2 }
    if ($name -ceq 'loopback-wire.jsonl') { $content = "{}`n" * 40004; $records = 40004 }
    if ($name -ceq 'control.jsonl') { $content = ('x' * ($chunkBytes + 3)) + "`n" }
    $bytes = [Text.Encoding]::UTF8.GetBytes($content)
    $raw[$prefix + $name] = $bytes
    $streams[$name] = @{ bytes = $bytes.Length; records = $records; sha256 = Get-CopyoutSha256 $bytes }
}
$measurement = @{
    cursorRepeatComplete = $true; leaseRestored = $true; allChildrenJoined = $true; identity = $readiness.identity
    streams = $streams; transcriptSha256 = $streams['loopback-wire.jsonl'].sha256
}
$raw[$prefix + 'result.json'] = [Text.Encoding]::UTF8.GetBytes(($measurement | ConvertTo-Json -Depth 10 -Compress))
$raw[$prefix + 'loopback-ready.json'] = [Text.Encoding]::UTF8.GetBytes(($readiness | ConvertTo-Json -Depth 10 -Compress))
$report = @{
    phase = 'complete'; ok = $true; exerciseProcessExit = 'verified'; nativeProcessExit = 'verified'; cleanupErrors = @()
    runId = 'c' * 32; consoleTaskExit = @{ Exercise = 0x2E21 }
    console = @{ Exercise = @{ e3PilotRecoveryRequired = $false; childrenJoined = $true
        e3Cursor = @{ mode = 'cursor-repeat-guarded'; operatorNonce = $OperatorNonce; measurement = $measurement
            resultSha256 = Get-CopyoutSha256 $raw[$prefix + 'result.json'] } } }
}

function Read-Exact([string]$Relative, [int]$Limit) {
    if ($Relative -cnotin $raw.Keys -or $raw[$Relative].Length -gt $Limit) { throw 'Unexpected file read.' }
    return ,$raw[$Relative]
}
function Read-GuardedChunk([string]$Relative, [long]$Size, [long]$Start, [int]$Count) {
    if ($Relative -cnotin $raw.Keys -or $raw[$Relative].Length -ne $Size) { throw 'Unexpected stream read.' }
    $page = [byte[]]::new($Count)
    [Array]::Copy($raw[$Relative], $Start, $page, 0L, [long]$Count)
    return ,$page
}
function Capture-Output([scriptblock]$Action) {
    $original = [Console]::Out
    $writer = [IO.StringWriter]::new()
    try {
        [Console]::SetOut($writer)
        & $Action
        return $writer.ToString().TrimEnd()
    } finally {
        [Console]::SetOut($original)
        $writer.Dispose()
    }
}

$reportBytes = [Text.Encoding]::UTF8.GetBytes(($report | ConvertTo-Json -Depth 20 -Compress))
$nativeReport = Read-Json $reportBytes
$Mode = 'Manifest'
$manifestLine = Capture-Output { Write-GuardedEvidence $reportBytes $nativeReport }
if ($manifestLine -cnotmatch '^E3-CURSOR-MANIFEST (.+)$') { throw 'Missing guarded evidence manifest.' }
$manifestBytes = [Convert]::FromBase64String($Matches[1])
$manifest = Read-Json $manifestBytes
if ($manifest.files.Count -ne 12 -or $manifest.runNonce -cne $readiness.identity.runNonce -or
    $manifest.files[3].records -ne 40004 -or $manifest.files[-1].size -ne 0) { throw 'Wrong manifest inventory.' }

$Mode = 'Chunk'
$ManifestSha256 = Get-CopyoutSha256 $manifestBytes
$Role = 'control.jsonl'
foreach ($Offset in 0, $chunkBytes) {
    $chunkLine = Capture-Output { Write-GuardedEvidence $reportBytes $nativeReport }
    if ($chunkLine -cnotmatch '^E3-CURSOR-CHUNK (.+)$') { throw 'Missing guarded evidence chunk.' }
    $chunk = Read-Json ([Convert]::FromBase64String($Matches[1]))
    $data = [Convert]::FromBase64String($chunk.base64)
    $expectedSize = [Math]::Min($chunkBytes, $raw[$prefix + $Role].Length - $Offset)
    if ($chunk.size -ne $expectedSize -or $data.Length -ne $expectedSize -or $chunk.offset -ne $Offset -or
        $chunk.role -cne $Role -or $chunk.manifestSha256 -cne $ManifestSha256 -or $chunk.sha256 -cne (Get-CopyoutSha256 $data)) {
        throw 'Chunk was not exactly bound to the role, offset, length and hashes.'
    }
}

foreach ($badRole in '..\private', 'sink.stderr.txt') {
    $Role = $badRole
    $Offset = 0
    $rejected = $false
    try { $null = Capture-Output { Write-GuardedEvidence $reportBytes $nativeReport } } catch { $rejected = $true }
    if (!$rejected) { throw 'Unexpected guarded copyout role or empty stream was accepted.' }
}
$Role = 'control.jsonl'
$ManifestSha256 = '0' * 64
$rejected = $false
try { $null = Capture-Output { Write-GuardedEvidence $reportBytes $nativeReport } } catch { $rejected = $true }
if (!$rejected) { throw 'Unexpected manifest pin was accepted.' }

$Mode = 'Manifest'
$nativeReport.console.Exercise.childrenJoined = $false
$rejected = $false
try { $null = Capture-Output { Write-GuardedEvidence $reportBytes $nativeReport } } catch { $rejected = $true }
if (!$rejected) { throw 'Guarded evidence was offered before all console children joined.' }
Write-Output 'Guarded manifest and pages enforce exact pinned files, bounded chunks and joined cleanup.'
