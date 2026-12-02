param(
    [Parameter(Mandatory)]
    [string]$RunId,
    [Parameter(Mandatory)]
    [int]$OwnerProcessId
)

$ErrorActionPreference = 'Stop'
# Enable the WinForms UI Automation provider in this dedicated Windows PowerShell process.
[AppContext]::SetSwitch('Switch.UseLegacyAccessibilityFeatures', $false)
[AppContext]::SetSwitch('Switch.UseLegacyAccessibilityFeatures.2', $false)
[AppContext]::SetSwitch('Switch.UseLegacyAccessibilityFeatures.3', $false)
Add-Type -Path (Join-Path $PSScriptRoot 'PhaseZeroFixture.cs') -ReferencedAssemblies System.Drawing, System.Windows.Forms
[BackstagePhaseZeroFixture]::Run($RunId, $OwnerProcessId)
