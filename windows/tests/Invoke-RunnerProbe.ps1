$ErrorActionPreference = 'Stop'

$osVersion = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$audioDevices = @(Get-CimInstance -ClassName Win32_PnPEntity -Filter "PNPClass = 'AudioEndpoint'" -ErrorAction SilentlyContinue)
$rdpService = Get-CimInstance -ClassName Win32_Service -Filter "Name = 'TermService'" -ErrorAction SilentlyContinue
$kitsRoot = Get-ItemPropertyValue 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -Name KitsRoot10 -ErrorAction SilentlyContinue
$driverHeaders = if ($kitsRoot -and (Test-Path -LiteralPath (Join-Path $kitsRoot 'Include'))) {
    @(Get-ChildItem -LiteralPath (Join-Path $kitsRoot 'Include') -Filter IddCx.h -Recurse -File).Count
} else { 0 }
$inventory = [ordered]@{
    schema = 1
    image = $env:ImageOS
    imageVersion = $env:ImageVersion
    architecture = $env:RUNNER_ARCH
    edition = $osVersion.EditionID
    build = $osVersion.CurrentBuildNumber
    runnerSessionId = (Get-Process -Id $PID).SessionId
    audioEndpoints = $audioDevices.Count
    remoteDesktopServiceState = $rdpService.State
    pnputilAvailable = [bool](Get-Command pnputil.exe -ErrorAction SilentlyContinue)
    iddCxHeaderCount = $driverHeaders
}

$worker = Join-Path $PSScriptRoot 'Invoke-DesktopProbe.ps1'
$windowsPowerShell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$desktop = & $windowsPowerShell -NoProfile -ExecutionPolicy RemoteSigned -File $worker -TimeoutSeconds 45 -Observe
$inventory.desktopProbe = ($desktop | Out-String) | ConvertFrom-Json
$json = $inventory | ConvertTo-Json -Depth 10
$json
if ($env:GITHUB_STEP_SUMMARY) {
    @('### E14 runner capability evidence', '', '```json', $json, '```') | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Encoding utf8
}
