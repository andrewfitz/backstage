#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Load only the case sequencing function. The regression must never start the
# console worker or invoke a Windows native display operation.
$tokens = $null
$errors = $null
$source = Join-Path $PSScriptRoot 'Run-ArmE2Console.ps1'
$ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
$exercise = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Invoke-Exercise'
}, $false)
if (-not $exercise) { throw 'Exercise function is absent.' }
. ([scriptblock]::Create($exercise.Extent.Text))

function Invoke-LoggedProbe([string]$Name, [string]$Program, [string[]]$ProbeArguments) {
    $calls.Add($Name)
    if ($Name -eq 'e2-100' -and $failure -eq 'probe') { throw 'injected probe error' }
}

function Get-Content([string]$LiteralPath) {
    if ((Split-Path -Leaf $LiteralPath) -ne 'discover.stdout.txt') {
        throw "Unexpected evidence read: $LiteralPath"
    }
    @{
        event = 'interface'
        data = @{
            devicePath = '\\?\ROOT#BACKSTAGEDISPLAY#0000#{75af3b33-656e-4d8b-b70a-2b58b93ebb38}'
            instanceId = 'ROOT\BACKSTAGEDISPLAY\0000'
            interfaceGuid = '{75af3b33-656e-4d8b-b70a-2b58b93ebb38}'
        }
    } | ConvertTo-Json -Compress
}

function Assert-Complete([string]$Name) {
    if ($Name -eq 'e2-100' -and $failure -eq 'completion') { throw 'injected completion error' }
}

function Assert-Baseline([string]$After) {
    if ($After -eq 'e2-100' -and $failure -eq 'baseline') { throw 'injected baseline error' }
}

$probe = 'probe'
$contract = 'contract'
$pins = @('computer', 'guid', 'mac')
$out = '.'
$result = @{}
foreach ($failure in 'probe', 'completion', 'baseline') {
    $calls = [Collections.Generic.List[string]]::new()
    $message = $null
    try { Invoke-Exercise }
    catch { $message = $_.Exception.Message }
    if ($message -ne "injected $failure error" -or ($calls -join ',') -ne 'discover,control-contract,e2-100') {
        throw "Later cases may have run after $failure failure. Calls: $($calls -join ','). Error: $message"
    }
}
Write-Output 'ARM E2 stops after a probe, completion or topology failure.'
