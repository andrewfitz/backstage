param(
    [Parameter(Mandatory)]
    [string]$RunId,
    [Parameter(Mandatory)]
    [int]$OwnerProcessId,
    [string]$PreparedAssemblyPath,
    [ValidatePattern('^[a-fA-F0-9]{64}$')][string]$PreparedAssemblySha256
)

$ErrorActionPreference = 'Stop'
# Enable the WinForms UI Automation provider in this dedicated Windows PowerShell process.
[AppContext]::SetSwitch('Switch.UseLegacyAccessibilityFeatures', $false)
[AppContext]::SetSwitch('Switch.UseLegacyAccessibilityFeatures.2', $false)
[AppContext]::SetSwitch('Switch.UseLegacyAccessibilityFeatures.3', $false)
if ([bool]$PreparedAssemblyPath -ne [bool]$PreparedAssemblySha256) {
    throw 'Supply both the prepared fixture assembly path and its SHA-256.'
}
if ($PreparedAssemblyPath) {
    if ((Get-FileHash -LiteralPath $PreparedAssemblyPath -Algorithm SHA256).Hash -ine $PreparedAssemblySha256) {
        throw 'Unexpected prepared fixture assembly SHA-256.'
    }
    Add-Type -Path $PreparedAssemblyPath
} else {
    Add-Type -Path (Join-Path $PSScriptRoot 'PhaseZeroFixture.cs') -ReferencedAssemblies System.Drawing, System.Windows.Forms
}
[BackstagePhaseZeroFixture]::Run($RunId, $OwnerProcessId)
