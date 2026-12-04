#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

foreach ($scriptName in 'Start-ArmE2Verified.ps1', 'Run-ArmE2Console.ps1', 'Invoke-ArmE2.ps1') {
    $tokens = $null
    $errors = $null
    $source = Join-Path $PSScriptRoot $scriptName
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$tokens, [ref]$errors)
    if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
}

$definition = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Remove-X64FrameInstall'
}, $false)
if (-not $definition) { throw 'Missing x64 installer cleanup function.' }
. ([scriptblock]::Create($definition.Extent.Text))

function Test-Path { param($LiteralPath) $script:signerRemains }
function Save-Report {}
function Get-PnpDevice {}
function Get-BackstageNodes { param($Devices) }
function Get-BackstagePackages { if ($script:packageRemains) { 'oem51.inf' } }
function Read-X64SigningJournal { $script:signingState }
function Invoke-X64FrameInstall([string]$Mode) {
    $script:installerMode = $Mode
    $script:signingState.phase = if ($Mode -eq 'Remove') { 'removed' } else { 'rolled-back' }
    $script:signingState.publishedInf = $null
    $script:signingState.trustedStores = @()
}

function Test-Cleanup([string]$Phase, [string]$ExpectedMode, [string]$ExpectedError) {
    $report = @{ x64Installer = @{ ownsState = $true; phase = ''; cleanupVerified = $false } }
    $script:signingState = @{
        phase = $Phase; publishedInf = 'oem51.inf'; trustedStores = @('Root'); thumbprint = 'A' * 40
    }
    $script:installerMode = ''
    $failure = ''
    try { Remove-X64FrameInstall }
    catch { $failure = $_.ToString() }
    if ($installerMode -cne $ExpectedMode -or $failure -notlike "$ExpectedError*" -or
        ($report.x64Installer.cleanupVerified -ne (-not $ExpectedError))) {
        throw "Unexpected cleanup result for phase ${Phase}: $failure"
    }
}

$signerRemains = $false
$packageRemains = $false
Test-Cleanup 'installed' 'Remove' ''
Test-Cleanup 'staging' 'Rollback' ''
Test-Cleanup 'device-reboot' '' 'The x64 installer requires recovery'
$signerRemains = $true
Test-Cleanup 'installed' 'Remove' 'The trial signer remains'
$signerRemains = $false
$packageRemains = $true
Test-Cleanup 'installed' 'Remove' 'A Backstage devnode or package remains'
Write-Output 'x64 first-party E1 parser and cleanup checks passed.'

$baselineDefinition = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Test-E1BaselineDisplay'
}, $false)
if (-not $baselineDefinition) { throw 'Missing E1 baseline display predicate.' }
. ([scriptblock]::Create($baselineDefinition.Extent.Text))

function Get-PnpDevice {
    param([string]$InstanceId, [switch]$PresentOnly)
    if (-not $PresentOnly -or $InstanceId -ine $originalAdapter) { throw 'Unexpected PnP lookup.' }
    [pscustomobject]@{ InstanceId = $InstanceId; Class = 'Display'; Status = 'OK' }
}

function Get-PnpDeviceProperty {
    param([string]$InstanceId, [string]$KeyName)
    if ($InstanceId -ine $originalAdapter) { throw 'Unexpected PnP property lookup.' }
    $value = switch ($KeyName) {
        'DEVPKEY_Device_DriverInfPath' { $script:inboxInf }
        'DEVPKEY_Device_Service' { 'BasicDisplay' }
        default { throw 'Unexpected device property.' }
    }
    [pscustomobject]@{ Data = $value }
}

$originalAdapter = 'PCI\VEN_1234&DEV_1111&SUBSYS_11001AF4&REV_02\3&11583659&0&10'
$originalMonitor = '\\?\DISPLAY#Default_Monitor#4&8a8e2aa&0&UID0#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}'
$script:inboxInf = 'display.inf'
$path = @{
    adapter_instance = $originalAdapter; monitor_path = $originalMonitor
    source = @(25965, 0); target = @(25965, 0)
    mode = @{ outputTechnology = -1; pathFlags = 9; targetAvailable = $true }
}
if (-not (Test-E1BaselineDisplay @($path) $true)) { throw 'Expected the verified Q35 BasicDisplay baseline.' }
if (Test-E1BaselineDisplay @($path) $false) { throw 'The default baseline accepted OTHER.' }
if (Test-E1BaselineDisplay @($path, $path) $true) { throw 'An ambiguous baseline was accepted.' }
$wrongAdapter = $path.Clone()
$wrongAdapter.adapter_instance = 'ROOT\BACKSTAGEDISPLAY\0000'
if (Test-E1BaselineDisplay @($wrongAdapter) $true) { throw 'The virtual trial adapter was accepted as the original display.' }
$wrongMonitor = $path.Clone()
$wrongMonitor.monitor_path = '\\?\DISPLAY#Backstage#4&8a8e2aa&0&UID0#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}'
if (Test-E1BaselineDisplay @($wrongMonitor) $true) { throw 'An unrelated monitor was accepted.' }
$otherTarget = $path.Clone()
$otherTarget.target = @(3261, 0)
if (Test-E1BaselineDisplay @($otherTarget) $true) { throw 'A target on a different adapter was accepted.' }
$script:inboxInf = 'oem51.inf'
if (Test-E1BaselineDisplay @($path) $true) { throw 'A non-inbox driver binding was accepted.' }
$path.mode.outputTechnology = 17
if (Test-E1BaselineDisplay @($path) $true) { throw 'An indirect virtual connector was accepted.' }
$path.mode.outputTechnology = 5
if (-not (Test-E1BaselineDisplay @($path) $false)) { throw 'The existing direct connector policy changed.' }
$path.mode.targetAvailable = $false
if (Test-E1BaselineDisplay @($path) $true) { throw 'An unavailable display was accepted.' }
$path.mode.targetAvailable = $true
$path.mode.pathFlags = 8
if (Test-E1BaselineDisplay @($path) $true) { throw 'An inactive display was accepted.' }
Write-Output 'Native x64 Q35 baseline display checks passed.'

$proofDefinition = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Assert-E1Q35Proof'
}, $false)
if (-not $proofDefinition) { throw 'Missing independent Q35 proof verifier.' }
. ([scriptblock]::Create($proofDefinition.Extent.Text))
$proof = @{
    adapterInstance = $originalAdapter; monitorPath = $originalMonitor; targetId = 0
    gdiName = '\\.\DISPLAY1'; pathOutputTechnology = -1; nameOutputTechnology = -1
    driverInf = 'display.inf'
}
Assert-E1Q35Proof $path $proof
foreach ($mutation in @(@{ targetId = 1 }, @{ nameOutputTechnology = 17 }, @{ gdiName = 'DISPLAY1' })) {
    $changed = $proof.Clone()
    foreach ($key in $mutation.Keys) { $changed[$key] = $mutation[$key] }
    $rejected = $false
    try { Assert-E1Q35Proof $path $changed }
    catch { $rejected = $true }
    if (-not $rejected) { throw 'Accepted an altered independent Q35 proof.' }
}
Write-Output 'Independent x64 Q35 witness matching checks passed.'

foreach ($name in 'Invoke-Cleanup', 'Complete-TrialReport') {
    $definition = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name
    }, $false)
    if (-not $definition) { throw "Missing trial disposition function $name." }
    . ([scriptblock]::Create($definition.Extent.Text))
}
$FirstPartyE1 = $true
$X64FirstPartyE1 = $true
$success = $true
$report = @{
    ok = $false; phase = 'cleanup'; cleanupErrors = @()
    exerciseProcessExit = 'verified'; nativeProcessExit = 'verified'
    frameCapture = @{ configuration = 'removed'; dumpsRemoved = $true }
    x64Installer = @{ ownsState = $true; cleanupVerified = $true }
}
Complete-TrialReport
if (-not $report.ok -or $report.phase -cne 'complete') { throw 'A verified cleanup did not complete.' }
foreach ($operation in 'Verify console topology baseline', 'Verify PnP baseline', 'Verify stock boot policy') {
    $report.cleanupErrors = @()
    Invoke-Cleanup $operation { throw 'Original state differs.' }
    Complete-TrialReport
    if ($report.ok -or $report.phase -cne 'recovery-required' -or $report.cleanupErrors.Count -ne 1) {
        throw "Restoration failure was not marked for recovery: $operation."
    }
}
Write-Output 'Failed x64 restoration keeps the final disposition recovery-required.'

$workerPath = Join-Path $PSScriptRoot 'Run-ArmE2Console.ps1'
$workerAst = [System.Management.Automation.Language.Parser]::ParseFile($workerPath, [ref]$tokens, [ref]$errors)
$leaseEvidenceDefinition = $workerAst.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Read-Q35DefaultLeaseEvidence'
}, $false)
if (-not $leaseEvidenceDefinition) { throw 'Missing Q35 lease-only evidence verifier.' }
. ([scriptblock]::Create($leaseEvidenceDefinition.Extent.Text))
$leaseEvents = @(
    [pscustomobject]@{ event = 'q35-default-lease-acquiring'; data = @{ slot = 1 } }
    [pscustomobject]@{ event = 'q35-default-lease-acquire-result'; data = @{ slot = 1; ok = $true } }
    [pscustomobject]@{ event = 'q35-default-lease-owner-closed'; data = @{ slot = 1 } }
    [pscustomobject]@{ event = 'q35-default-lease-lingering'; data = @{ slot = 1; remainingMs = 14900; afterCloseMs = 100 } }
    [pscustomobject]@{ event = 'q35-default-lease-expired'; data = @{ slot = 1; naturalExpiry = $true; afterCloseMs = 15100 } }
    [pscustomobject]@{ event = 'production-cleanup'; data = @{
        allSlotsFree = $true; originalTopologyRestored = $true
        originalSavedTopologyRestored = $true; releaseErrors = @()
    } }
    [pscustomobject]@{ event = 'complete'; data = @{ ok = $true } }
)
$null = Read-Q35DefaultLeaseEvidence $leaseEvents
foreach ($invalid in @(
    @{ data = $leaseEvents[3].data; key = 'remainingMs'; value = 15001 },
    @{ data = $leaseEvents[3].data; key = 'remainingMs'; value = 2000 },
    @{ data = $leaseEvents[4].data; key = 'afterCloseMs'; value = 18001 },
    @{ data = $leaseEvents[5].data; key = 'originalSavedTopologyRestored'; value = $false }
)) {
    $saved = $invalid.data[$invalid.key]
    $invalid.data[$invalid.key] = $invalid.value
    $rejected = $false
    try { $null = Read-Q35DefaultLeaseEvidence $leaseEvents }
    catch { $rejected = $true }
    $invalid.data[$invalid.key] = $saved
    if (-not $rejected) { throw "The lease-only verifier accepted altered $($invalid.key)." }
}
Write-Output 'Q35 default-home lease evidence checks passed.'
