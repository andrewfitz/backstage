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
