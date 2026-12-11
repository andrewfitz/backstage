#Requires -Version 5.1
#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ExpectedComputerName,
    [Parameter(Mandatory)][guid]$ExpectedMachineGuid,
    [Parameter(Mandatory)][ValidatePattern('^(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}$')][string]$ExpectedMacAddress,
    [Parameter(Mandatory)][ValidatePattern('^S-\d+(?:-\d+)+$')][string]$ProfileSid,
    [Parameter(Mandatory)][string]$Selection,
    [Parameter(Mandatory)][ValidatePattern('^[a-z][a-z0-9-]{0,47}$')][string]$Stage,
    [Parameter(Mandatory)][string]$OutputPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Read-RegistryValue($Key, [string]$Name) {
    if ($null -eq $Key -or $Name -notin @($Key.GetValueNames())) { return $null }
    $kind = $Key.GetValueKind($Name).ToString()
    $data = $Key.GetValue($Name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    if ($data -is [byte[]]) { $data = [Convert]::ToBase64String($data) }
    return [ordered]@{ kind = $kind; data = $data }
}

function Read-RegistryTree($Key) {
    $values = [ordered]@{}
    foreach ($name in ($Key.GetValueNames() | Sort-Object)) { $values[$name] = Read-RegistryValue $Key $name }
    $children = [ordered]@{}
    foreach ($name in ($Key.GetSubKeyNames() | Sort-Object)) {
        $child = $Key.OpenSubKey($name)
        if ($null -eq $child) { throw "The owned registry subkey disappeared during capture: $($Key.Name)\$name" }
        try { $children[$name] = Read-RegistryTree $child } finally { $child.Dispose() }
    }
    return [ordered]@{ values = $values; children = $children }
}

function Read-RegistryScope($Base, [string]$Subkey, [string]$ValueName) {
    $key = $Base.OpenSubKey($Subkey)
    if ($null -eq $key) { return $null }
    try {
        if ($ValueName) { return Read-RegistryValue $key $ValueName }
        return Read-RegistryTree $key
    } finally { $key.Dispose() }
}

function Read-OwnedRegistry($Manifest) {
    $uninstallRoot = 'Software\Microsoft\Windows\CurrentVersion\Uninstall'
    $uninstall = [ordered]@{}
    $run = [ordered]@{}
    $paths = [ordered]@{}
    foreach ($view in 'Registry64', 'Registry32') {
        $machine = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', $view)
        $users = [Microsoft.Win32.RegistryKey]::OpenBaseKey('Users', $view)
        try {
            $target = $users.OpenSubKey($ProfileSid)
            if ($null -eq $target) { throw 'The pinned Windows user profile must be loaded.' }
            try {
                foreach ($name in $Manifest.uninstallKeys) {
                    $key = "$uninstallRoot\$name"
                    $uninstall["machine/$view/$name"] = Read-RegistryScope $machine $key
                    $uninstall["profile/$view/$name"] = Read-RegistryScope $target $key
                }
                $run[$view] = Read-RegistryScope $target 'Software\Microsoft\Windows\CurrentVersion\Run' 'Backstage'
                if ($view -eq 'Registry64') {
                    $paths.machine = Read-RegistryScope $machine 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment' 'Path'
                    $paths.profile = Read-RegistryScope $target 'Environment' 'Path'
                }
            } finally { $target.Dispose() }
        } finally { $users.Dispose(); $machine.Dispose() }
    }
    return [ordered]@{ uninstall = $uninstall; run = $run; path = $paths }
}

function Read-OwnedDevices($Manifest) {
    $present = @{}
    foreach ($device in (Get-PnpDevice -PresentOnly)) { $present[[string]$device.InstanceId] = $true }
    foreach ($device in (Get-PnpDevice | Sort-Object InstanceId)) {
        $id = [string]$device.InstanceId
        if (-not $id.StartsWith($Manifest.deviceInstancePrefix, [StringComparison]::OrdinalIgnoreCase)) { continue }
        $properties = @{}
        foreach ($entry in (Get-PnpDeviceProperty -InstanceId $id)) { $properties[$entry.KeyName] = $entry.Data }
        $hardwareIds = @($properties['DEVPKEY_Device_HardwareIds'] | Where-Object { $_ })
        if ($Manifest.hardwareId -notin $hardwareIds) { continue }
        [ordered]@{
            instanceId = $id; present = $present.ContainsKey($id); class = [string]$device.Class
            status = [string]$device.Status; hardwareIds = $hardwareIds
            driverInf = $properties['DEVPKEY_Device_DriverInfPath']
            problemCode = $properties['DEVPKEY_Device_ProblemCode']
        }
    }
}

function Read-OwnedDriverPackages($Manifest, [string]$LogPath) {
    foreach ($driver in (Get-WindowsDriver -Online -LogPath $LogPath | Sort-Object Driver)) {
        if (-not $driver.OriginalFileName -or $driver.ProviderName -ine $Manifest.driverProvider -or
            [IO.Path]::GetFileName($driver.OriginalFileName) -ine $Manifest.driverInf) { continue }
        $originalInf = (Get-Item -LiteralPath $driver.OriginalFileName).FullName
        $directory = [IO.Path]::GetDirectoryName($originalInf)
        $files = [ordered]@{}
        foreach ($file in (Get-ChildItem -LiteralPath $directory -File -Recurse | Sort-Object FullName)) {
            $relative = $file.FullName.Substring($directory.Length + 1).Replace('\', '/')
            $files[$relative] = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        }
        [ordered]@{
            publishedInf = [string]$driver.Driver; originalInf = $originalInf
            provider = [string]$driver.ProviderName; class = [string]$driver.ClassName
            version = [string]$driver.Version; files = $files
        }
    }
}

function Read-OwnedSigners($Manifest) {
    foreach ($scope in 'LocalMachine', 'CurrentUser') {
        foreach ($store in 'Root', 'TrustedPublisher', 'My') {
            $certificates = [Security.Cryptography.X509Certificates.X509Store]::new($store, $scope)
            try {
                try {
                    $certificates.Open([Security.Cryptography.X509Certificates.OpenFlags]::OpenExistingOnly)
                } catch {
                    # Missing stores are distinct from a certificate query denied by the OS.
                    $detail = $_.Exception
                    while ($detail.InnerException) { $detail = $detail.InnerException }
                    if ($detail.HResult -in -2146885628, -2147024894) { continue }
                    throw
                }
                foreach ($cert in ($certificates.Certificates | Sort-Object Thumbprint)) {
                    if (-not $cert.Subject.StartsWith($Manifest.signerSubjectPrefix, [StringComparison]::OrdinalIgnoreCase)) { continue }
                    [ordered]@{
                        store = "$scope/$store"; thumbprint = $cert.Thumbprint.ToUpperInvariant()
                        subject = $cert.Subject; issuer = $cert.Issuer; serial = $cert.SerialNumber
                        hasPrivateKey = $cert.HasPrivateKey
                    }
                }
            } finally { $certificates.Dispose() }
        }
    }
}

function Read-OwnedTask {
    # The product's default-home task uses the same exact SID-bound name.
    $service = New-Object -ComObject 'Schedule.Service'
    $service.Connect()
    $task = Get-ExactTask ($service.GetFolder('\')) "Backstage Daemon $ProfileSid"
    if ($null -eq $task) { return $null }
    $owner = [string]$task.Definition.Principal.UserId
    if ($owner -notmatch '^S-\d+(?:-\d+)+$') {
        $owner = [Security.Principal.NTAccount]::new($owner).Translate([Security.Principal.SecurityIdentifier]).Value
    }
    return [ordered]@{ path = [string]$task.Path; principalSid = $owner; xml = [string]$task.Xml }
}

$shared = Join-Path $PSScriptRoot '..\..\suites'
$identity = & (Join-Path $shared 'GuestIdentity.ps1') | ConvertFrom-Json
$mac = ($ExpectedMacAddress -replace '[:-]').ToLowerInvariant()
if ($ExpectedMachineGuid -eq [guid]::Empty -or $mac -eq '000000000000' -or
    ([Convert]::ToInt32($mac.Substring(0, 2), 16) -band 1) -or
    $identity.name -ine $ExpectedComputerName -or [guid]$identity.guid -ne $ExpectedMachineGuid -or
    @($identity.macs | Where-Object { ($_ -replace '[:-]') -ieq $mac }).Count -ne 1) {
    throw 'The computer name, MachineGuid and NIC do not match the pinned disposable guest.'
}
$os = Get-CimInstance -ClassName Win32_OperatingSystem
if ($os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 26100) { throw 'Use a Windows 11 guest with build 26100 or later.' }

$manifest = Get-Content -Raw -LiteralPath $Selection | ConvertFrom-Json
if ($manifest.installDirectory -notmatch '^[A-Za-z]:\\[^\r\n]+\\Backstage$' -or
    $manifest.deviceInstancePrefix -notmatch '^(ROOT|SWD)\\[a-z0-9_.&-]+\\$' -or
    $manifest.hardwareId -notmatch 'Backstage' -or $manifest.driverInf -notmatch '^Backstage[a-z0-9_-]*\.inf$' -or
    [string]::IsNullOrWhiteSpace($manifest.driverProvider) -or $manifest.signerSubjectPrefix -notmatch '^CN=Backstage .+' -or
    @($manifest.uninstallKeys).Count -lt 1 -or @($manifest.uninstallKeys | Where-Object { $_ -notmatch '^[a-z0-9_.{}-]+$' }).Count) {
    throw 'Select the explicit Backstage-owned installer identifiers described in README.md.'
}
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputPath)
$log = "$output.dism.log"
if (Test-Path -LiteralPath $output) { throw 'Choose a new snapshot path for this stage.' }
if ((Test-Path -LiteralPath $log) -or -not (Test-Path -LiteralPath (Split-Path $output) -PathType Container)) {
    throw 'The evidence directory must exist and the companion DISM log must be new.'
}

. (Join-Path $shared 'SuiteTask.ps1')
if (-not ('BackstageSetupEvidence' -as [type])) {
    Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;

public static class BackstageSetupEvidence
{
    [DllImport("wtsapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool WTSIsChildSessionsEnabled([MarshalAs(UnmanagedType.Bool)] out bool enabled);
}
'@
}
$childEnabled = $false
$childRead = [BackstageSetupEvidence]::WTSIsChildSessionsEnabled([ref]$childEnabled)
$childError = if ($childRead) { $null } else { [Runtime.InteropServices.Marshal]::GetLastWin32Error() }
$reader = [Security.Principal.WindowsIdentity]::GetCurrent()
try { $collector = $reader.User.Value } finally { $reader.Dispose() }
$metadata = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) 'Backstage\machine.json'
$state = [ordered]@{
    registry = Read-OwnedRegistry $manifest
    devices = @(Read-OwnedDevices $manifest)
    drivers = @(Read-OwnedDriverPackages $manifest $log)
    signers = @(Read-OwnedSigners $manifest)
    task = Read-OwnedTask
    childSessions = [ordered]@{ enabled = if ($childRead) { $childEnabled } else { $null }; error = $childError }
    installDirectoryPresent = Test-Path -LiteralPath $manifest.installDirectory -PathType Container
    machineJsonSha256 = if (Test-Path -LiteralPath $metadata -PathType Leaf) {
        (Get-FileHash -LiteralPath $metadata -Algorithm SHA256).Hash.ToLowerInvariant()
    } else { $null }
}
$document = [ordered]@{
    schema = 1; source = 'windows'; stage = $Stage
    capturedAt = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.ffffffZ')
    host = [ordered]@{
        name = $identity.name; guid = $ExpectedMachineGuid.ToString(); mac = $mac
        build = [int]$os.BuildNumber; profileSid = $ProfileSid; collectorSid = $collector
    }
    selection = $manifest; state = $state
}
$json = $document | ConvertTo-Json -Depth 100
$stream = [IO.File]::Open($output, [IO.FileMode]::CreateNew)
try {
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes($json + [Environment]::NewLine)
    $stream.Write($bytes, 0, $bytes.Length)
} finally { $stream.Dispose() }
Write-Output $output
