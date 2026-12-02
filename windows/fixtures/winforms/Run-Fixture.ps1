param(
    [Parameter(Mandatory)]
    [string]$RunId,
    [Parameter(Mandatory)]
    [int]$OwnerProcessId
)

$ErrorActionPreference = 'Stop'
Add-Type -Path (Join-Path $PSScriptRoot 'PhaseZeroFixture.cs') -ReferencedAssemblies System.Drawing, System.Windows.Forms
[BackstagePhaseZeroFixture]::Run($RunId, $OwnerProcessId)
