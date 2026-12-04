$ErrorActionPreference = 'Stop'
$names = @('Start-ArmE2Verified.ps1', 'Invoke-ArmE2.ps1', 'Run-ArmE2Console.ps1',
    'Stage-E3PilotGrant.ps1', 'Read-E3PilotEvidence.ps1')
$parsed = @{}
foreach ($name in $names) {
    $tokens = $null
    $issues = $null
    $parsed[$name] = [Management.Automation.Language.Parser]::ParseFile(
        (Join-Path $PSScriptRoot $name), [ref]$tokens, [ref]$issues)
    if ($issues.Count) { throw "$name did not parse: $issues" }
    $inlineConditionals = $parsed[$name].FindAll({
        param($node)
        if ($node -isnot [Management.Automation.Language.HashtableAst]) { return $false }
        foreach ($pair in $node.KeyValuePairs) {
            if ($pair.Item2 -is [Management.Automation.Language.IfStatementAst]) { return $true }
        }
        return $false
    }, $true)
    if ($inlineConditionals.Count) { throw "$name has a conditional directly inside a hashtable value." }
}
$writer = $parsed['Read-E3PilotEvidence.ps1'].Find({
    param($node)
    $node -is [Management.Automation.Language.StringConstantExpressionAst] -and
        $node.Value.Contains('class E3PilotCopyout')
}, $true)
Add-Type -TypeDefinition $writer.Value

$function = $parsed['Run-ArmE2Console.ps1'].Find({
    param($node)
    $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq 'Get-E3PilotResult'
}, $true)
. ([scriptblock]::Create($function.Extent.Text))
$saveFunction = $parsed['Invoke-ArmE2.ps1'].Find({
    param($node)
    $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -ceq 'Save-ConsoleConfig'
}, $true)
. ([scriptblock]::Create($saveFunction.Extent.Text))
$temporary = Join-Path ([IO.Path]::GetTempPath()) ("e3-offline-" + [guid]::NewGuid().ToString('N'))
$config = @{ output = $temporary }
$directory = Join-Path $temporary 'E3Cursor'
New-Item -Path $directory -ItemType Directory | Out-Null
$path = Join-Path $directory 'result.json'
try {
    $sample = @{
        cursorRepeatComplete = $true; leaseRestored = $true; allChildrenJoined = $true
        guestRawInputWitness = $true; signature = ('a' * 64); transcriptSha256 = ('b' * 64)
        baselineRawInputSha256 = ('c' * 64)
        identity = @{ phase = 'baseline'; trials = 1; runNonce = ('a' * 32); leaseNonce = ('b' * 32) }
        processes = @('control', 'events', 'observer', 'sink' | ForEach-Object {
            @{ name = $_; joined = $true; forced = $false; exit = 0; errors = @() }
        })
    }
    function Save-Sample { $sample | ConvertTo-Json -Depth 7 | Set-Content -LiteralPath $path }
    function Require-Refusal([string]$Mode) {
        $rejected = $false
        try { $null = Get-E3PilotResult $Mode }
        catch { $rejected = $true }
        if (!$rejected) { throw 'Expected refusal for invalid E3 pilot disposition.' }
    }
    Save-Sample
    if (!(Get-E3PilotResult 'cursor-repeat-baseline-1').cursorRepeatComplete) { throw 'Expected a valid baseline.' }
    Require-Refusal 'cursor-repeat-guarded-smoke-2'
    $sample.guestRawInputWitness = $false
    Save-Sample
    Require-Refusal 'cursor-repeat-baseline-1'
    $sample.identity.phase = 'guarded-smoke'
    $sample.identity.trials = 2
    Save-Sample
    if (!(Get-E3PilotResult 'cursor-repeat-guarded-smoke-2').cursorRepeatComplete) { throw 'Expected valid smoke.' }
    $sample.leaseRestored = $false
    Save-Sample
    Require-Refusal 'cursor-repeat-guarded-smoke-2'
    $sample.leaseRestored = $true
    $sample.allChildrenJoined = 'true'
    Save-Sample
    Require-Refusal 'cursor-repeat-guarded-smoke-2'
    $sample.allChildrenJoined = $true
    $sample.identity.phase = 'guarded'
    $sample.identity.trials = 10000
    Save-Sample
    $recordSha = $null
    $full = Get-E3PilotResult 'cursor-repeat-guarded' ([ref]$recordSha)
    if (!$full.cursorRepeatComplete -or $recordSha -cne (Get-FileHash -LiteralPath $path).Hash.ToLowerInvariant()) {
        throw 'Full guarded worker result did not retain the exact joined byte hash.'
    }
} finally {
    [IO.File]::Delete($path)
    [IO.Directory]::Delete($directory)
    [IO.Directory]::Delete($temporary)
}

$config = Join-Path ([IO.Path]::GetTempPath()) ("e3-config-offline-" + [guid]::NewGuid().ToString('N') + '.json')
$consoleOutput = 'console'
$consoleSid = @{ Value = 'offline' }
$ExpectedComputerName = 'offline'
$machineGuid = 'offline'
$mac = 'offline'
$PinnedInputs = @{ 'fixture.exe' = ('A' * 64) }
$ArchiveSha256 = 'B' * 64
$consolePackage = 'package'
$e3Config = 'cursor-config.json'
$report = @{ console = @{}; signedDllSha256 = 'offline'; catalogSha256 = 'offline' }
$FirstPartyE1 = [Management.Automation.SwitchParameter]$false
$FirstPartyE1Doctor = [Management.Automation.SwitchParameter]$false
$E8PreShow = [Management.Automation.SwitchParameter]$false
$E3FocusPin = $null
$captureDirectory = $frameTriggers = $frameMailbox = $null
try {
    $E3CursorPin = $null
    Save-ConsoleConfig
    $saved = Get-Content -LiteralPath $config -Raw | ConvertFrom-Json
    if ($saved.exerciseMode -cne 'e2' -or $null -ne $saved.PSObject.Properties['e3Cursor'] -or
        $saved.inputs.'fixture.exe' -cne ('A' * 64)) {
        throw 'The no-E3 configuration or protected input hash changed.'
    }
    [IO.File]::Delete($config)
    $E3CursorPin = @{ stage = 'stage'; python = 'python'; archiveSha256 = ('C' * 64); calibrationMode = 'legacy' }
    Save-ConsoleConfig
    $saved = Get-Content -LiteralPath $config -Raw | ConvertFrom-Json
    if ($saved.exerciseMode -cne 'e3-cursor' -or $saved.e3Cursor.calibrationMode -cne 'legacy' -or
        $saved.e3Cursor.PSObject.Properties['repeatMode'] -or
        $saved.e3Cursor.PSObject.Properties['operatorNonce']) {
        throw 'The existing one-pair configuration includes unexpected pilot fields.'
    }
    foreach ($mode in @('cursor-repeat-baseline-1', 'cursor-repeat-guarded-smoke-2')) {
        [IO.File]::Delete($config)
        $E3CursorPin.pilot = @{ repeatMode = $mode; operatorNonce = ('d' * 32); loopbackKey = ('e' * 64)
            rawMouseDeviceSha256 = ('f' * 64) }
        Save-ConsoleConfig
        $saved = Get-Content -LiteralPath $config -Raw | ConvertFrom-Json
        if ($saved.e3Cursor.repeatMode -cne $mode -or $saved.e3Cursor.operatorNonce -cne ('d' * 32) -or
            $saved.e3Cursor.PSObject.Properties['loopbackKey'] -or
            $saved.e3Cursor.PSObject.Properties['rawMouseDeviceSha256']) {
            throw 'The pilot console configuration changed or exposed its private key.'
        }
    }
} finally {
    [IO.File]::Delete($config)
    [IO.File]::Delete("$config.pending")
}
Write-Output 'Parsed five PowerShell files, compiled the handle verifier, and verified optional configs and cleanup gates.'
