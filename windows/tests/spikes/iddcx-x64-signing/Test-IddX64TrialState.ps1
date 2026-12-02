Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$source = Join-Path $PSScriptRoot 'Invoke-IddX64Signing.ps1'
$tokens = $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($source, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors | Out-String) }

foreach ($name in 'Save-State', 'Initialize-TrialEnumeration', 'Remove-TrialDevice') {
    $function = $ast.Find({ param($node)
        $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name
    }, $false)
    if (-not $function) { throw "Could not find $name in the trial runner." }
    . ([scriptblock]::Create($function.Extent.Text))
}

$callback = $ast.Find({ param($node)
    $node -is [Management.Automation.Language.ScriptBlockExpressionAst] -and $node.Extent.Text -match 'param\(\[string\]\$OwnedInstance\)'
}, $true)
if (-not $callback) { throw 'Could not find the root ownership callback.' }

# Exercise the real PowerShell delegate from managed code without calling Windows PnP.
Add-Type -TypeDefinition 'using System; public static class IddTrialJournalTest { public static void Invoke(string id, Action<string> record) { record(id); } }'
$rootSource = Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\iddcx-sample\IddSample.RootDevice.cs') -Raw
$create = $rootSource.IndexOf('Check(SetupDiCreateDeviceInfo(', [StringComparison]::Ordinal)
$journal = $rootSource.IndexOf('recordOwnership(RequestedInstance)', [StringComparison]::Ordinal)
$register = $rootSource.IndexOf('Check(SetupDiCallClassInstaller(RegisterDevice', [StringComparison]::Ordinal)
if ($create -lt 0 -or $journal -le $create -or $register -le $journal) {
    throw 'Exact ownership must be journaled after creation succeeds and before registration.'
}

$fixture = Join-Path ([IO.Path]::GetTempPath()) ('backstage-e1-trial-state-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($fixture)
$statePath = Join-Path $fixture 'trial.json'
$removed = [Collections.Generic.List[string]]::new()
function Remove-RootSamplePnpInstance($InstanceId) { $removed.Add("root:$InstanceId") }
function Remove-SamplePnpInstance($InstanceId) { $removed.Add("software:$InstanceId") }

try {
    $rootId = 'ROOT\BACKSTAGEE0IDDROOT\12345678901234567890123456789012'
    $state = [pscustomobject]@{ enumeration = 'Root'; deviceInstance = $null; publishedInf = 'oem42.inf' }
    Save-State
    [IddTrialJournalTest]::Invoke($rootId, [Action[string]]$callback.ScriptBlock.GetScriptBlock())

    $state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
    Initialize-TrialEnumeration -TrialState $state
    if ($state.deviceInstance -ne $rootId -or $state.enumeration -ne 'Root') {
        throw 'The exact root ID and enumeration method did not survive a state reload.'
    }

    $rejected = $false
    try { Initialize-TrialEnumeration -TrialState $state -Requested 'Software' }
    catch { $rejected = $_.Exception.Message -match 'prepared for Root' }
    if (-not $rejected) { throw 'An existing Root trial accepted a Software override.' }

    Remove-TrialDevice
    $retained = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
    if ($removed.Count -ne 1 -or $removed[0] -ne "root:$rootId" -or $retained.deviceInstance -or
        $retained.enumeration -ne 'Root' -or $retained.publishedInf -ne 'oem42.inf') {
        throw 'Root cleanup failed to preserve the recorded mode or exact package for expiry.'
    }

    $softwareId = 'SWD\BACKSTAGEE0IDD\oldinstance'
    $state = [pscustomobject]@{ deviceInstance = $softwareId; publishedInf = 'oem12.inf' }
    Initialize-TrialEnumeration -TrialState $state
    $rejected = $false
    try { Initialize-TrialEnumeration -TrialState $state -Requested 'Root' }
    catch { $rejected = $_.Exception.Message -match 'prepared for Software' }
    if (-not $rejected) { throw 'An old Software trial accepted a Root override.' }
    Remove-TrialDevice
    if ($removed.Count -ne 2 -or $removed[1] -ne "software:$softwareId") {
        throw 'An old trial failed to remove only the original software instance.'
    }
} finally { [IO.Directory]::Delete($fixture, $true) }

Write-Host 'Root ownership journal, persisted method, and exact legacy cleanup tests passed.'
