#Requires -Version 5.1
#Requires -RunAsAdministrator
<#
  Execute these bootstrap bytes from the trusted host over pinned SSH. The ZIP
  may be staged in a user-writable location. Its SHA-256 and the reference tool
  hashes must come independently from the host.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Archive,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$ArchiveSha256,
    [Parameter(Mandatory)][string]$RunDirectory,
    [Parameter(Mandatory)][string]$KitRoot,
    [Parameter(Mandatory)][ValidatePattern('^10\.0\.\d+\.\d+$')][string]$KitVersion,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$ExpectedSignToolSha256,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$ExpectedInf2CatSha256,
    [Parameter(Mandatory)][ValidatePattern('^[a-z0-9][a-z0-9_-]{0,14}$')][string]$ExpectedComputerName,
    [Parameter(Mandatory)][guid]$ExpectedMachineGuid,
    [Parameter(Mandatory)][ValidatePattern('^(?:[0-9a-f]{12}|(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2})$')][string]$ExpectedMacAddress,
    [ValidateRange(45, 1200)][int]$TaskWaitSeconds = 420,
    [switch]$FirstPartyE1,
    [switch]$FirstPartyE1Doctor
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($FirstPartyE1Doctor -and -not $FirstPartyE1) { throw 'FirstPartyE1Doctor requires FirstPartyE1.' }
$doctorPins = [ordered]@{
    'backstage.exe' = 'a7721266f6d9b25b1f8f566ef60f5ec0e7e54f84718ff2db3f24decc3a927d35'
    'backstage-tray.exe' = 'ac99b96e444af0534e5edc0a0b940a9060109b4eb9d67f485de3103391bd437f'
}
$systemDirectory = [Environment]::SystemDirectory
$env:SystemRoot = [IO.Directory]::GetParent($systemDirectory).FullName
$env:Path = "$systemDirectory;$([IO.Directory]::GetParent($systemDirectory).FullName)"
$env:PSModulePath = Join-Path $PSHOME 'Modules'
[Environment]::CurrentDirectory = $systemDirectory
$trustedOwners = @(
    'S-1-5-18' # SYSTEM
    'S-1-5-32-544' # Administrators
    'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464' # TrustedInstaller
)

function Assert-TrustedDirectory([IO.DirectoryInfo]$Directory, [bool]$AllowCreateDirectory) {
    if (-not $Directory.Exists -or ($Directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected an existing, non-reparse directory: $Directory."
    }
    $security = $Directory.GetAccessControl()
    if ($security.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trustedOwners) {
        throw "Directory owner is not trusted: $Directory."
    }
    $unsafe = [Security.AccessControl.FileSystemRights]'Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership,WriteAttributes,WriteExtendedAttributes,CreateFiles'
    if (-not $AllowCreateDirectory) { $unsafe = $unsafe -bor [Security.AccessControl.FileSystemRights]::CreateDirectories }
    foreach ($rule in $security.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq 'Allow' -and $rule.IdentityReference.Value -notin $trustedOwners -and
            -not ($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
            ([int64]$rule.FileSystemRights -band ([int64]$unsafe -bor 0x50000000))) {
            throw "Directory permissions allow an untrusted principal to change or replace protected content: $Directory."
        }
    }
}

function Assert-TrustedFile([string]$Path) {
    $file = [IO.FileInfo]::new($Path)
    if (-not $file.Exists -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected a protected regular file: $Path."
    }
    $security = $file.GetAccessControl()
    if ($security.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trustedOwners) {
        throw "File owner is not trusted: $Path."
    }
    $unsafe = [Security.AccessControl.FileSystemRights]'Delete,ChangePermissions,TakeOwnership,Write'
    foreach ($rule in $security.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq 'Allow' -and $rule.IdentityReference.Value -notin $trustedOwners -and
            ([int64]$rule.FileSystemRights -band ([int64]$unsafe -bor 0x50000000))) {
            throw "File permissions permit an untrusted writer: $Path."
        }
    }
}

function Get-Sha256([byte[]]$Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($sha.ComputeHash($Bytes)).Replace('-', '') }
    finally { $sha.Dispose() }
}

function Read-BoundedBytes([IO.Stream]$Stream, [int64]$MaximumLength) {
    $memory = [IO.MemoryStream]::new()
    try {
        $buffer = [byte[]]::new(65536)
        while (($used = $Stream.Read($buffer, 0, $buffer.Length)) -gt 0) {
            if ($memory.Length + $used -gt $MaximumLength) { throw 'Input exceeds the bootstrap size limit.' }
            $memory.Write($buffer, 0, $used)
        }
        return ,$memory.ToArray()
    } finally { $memory.Dispose() }
}

function Save-ProtectedBytes([string]$Path, [byte[]]$Bytes) {
    $security = [Security.AccessControl.FileSecurity]::new()
    $security.SetOwner([Security.Principal.SecurityIdentifier]::new($trustedOwners[1]))
    $security.SetAccessRuleProtection($true, $false)
    foreach ($sid in $trustedOwners[0], $trustedOwners[1], 'S-1-5-32-545') {
        $access = if ($sid -eq 'S-1-5-32-545') { 'ReadAndExecute' } else { 'FullControl' }
        $security.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            [Security.Principal.SecurityIdentifier]::new($sid), $access, 'Allow'))
    }
    $file = [IO.FileStream]::new($Path, [IO.FileMode]::CreateNew, [Security.AccessControl.FileSystemRights]::Write,
        [IO.FileShare]::None, 4096, [IO.FileOptions]::None, $security)
    try { $file.Write($Bytes, 0, $Bytes.Length); $file.Flush($true) }
    finally { $file.Dispose() }
}

$mac = $ExpectedMacAddress -replace '[:-]'
if ($ExpectedMachineGuid -eq [guid]::Empty -or $mac -eq '000000000000' -or
    $env:COMPUTERNAME -ine $ExpectedComputerName -or
    [guid](Get-ItemPropertyValue -Path 'HKLM:\SOFTWARE\Microsoft\Cryptography' -Name MachineGuid) -ne $ExpectedMachineGuid) {
    throw 'Bootstrap host does not match the pinned disposable guest.'
}
$computer = Get-CimInstance Win32_ComputerSystem
$nics = @(Get-CimInstance Win32_NetworkAdapter | Where-Object {
    $_.MACAddress -and ($_.MACAddress -replace '[:-]') -ieq $mac
})
$os = Get-CimInstance Win32_OperatingSystem
if ($nics.Count -ne 1 -or $computer.Manufacturer -notmatch 'QEMU|UTM|Apple' -or
    $computer.Model -notmatch 'QEMU|UTM|Virtual Machine' -or $os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 26100) {
    throw 'Bootstrap requires the pinned QEMU/UTM Windows 11 guest, build 26100 or newer.'
}
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
try {
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or
        $identity.Owner.Value -notin $trustedOwners) {
        throw 'Start the bootstrap with a privileged token whose default object owner is SYSTEM or Administrators.'
    }
} finally { $identity.Dispose() }

$programFiles = [IO.DirectoryInfo]::new([Environment]::GetFolderPath('ProgramFiles'))
if (-not [IO.Path]::IsPathRooted($RunDirectory) -or $RunDirectory -notmatch '^[a-z]:\\' -or $RunDirectory -match '["\r\n]') {
    throw 'RunDirectory must be an absolute local path.'
}
$run = [IO.DirectoryInfo]::new([IO.Path]::GetFullPath($RunDirectory))
if ($run.Parent.FullName -ine $programFiles.FullName -or $run.Name -notmatch '^Backstage-E2-[A-Za-z0-9_-]{1,70}$') {
    throw 'Choose a fresh Backstage-E2-<name> directory directly under native Program Files.'
}
Assert-TrustedDirectory $programFiles $false
for ($ancestor = $programFiles.Parent; $ancestor; $ancestor = $ancestor.Parent) {
    Assert-TrustedDirectory $ancestor $true
}
$osTools = @(
    (Join-Path $systemDirectory 'pnputil.exe')
    (Join-Path $systemDirectory 'WindowsPowerShell\v1.0\powershell.exe')
)
foreach ($tool in $osTools) {
    Assert-TrustedFile $tool
    for ($ancestor = [IO.FileInfo]::new($tool).Directory; $ancestor; $ancestor = $ancestor.Parent) {
        Assert-TrustedDirectory $ancestor ($null -eq $ancestor.Parent)
    }
}
$bundle = "$($run.FullName).inputs"
if ((Test-Path -LiteralPath $run.FullName) -or (Test-Path -LiteralPath $bundle)) {
    throw 'The requested run or input directory already exists.'
}

$archiveNames = @('Invoke-ArmE2.ps1', 'Run-ArmE2Console.ps1', 'IddSample.Native.cs',
    'backstage-display-probe.exe', 'control-contract.exe', 'BackstageDisplay.inf', 'BackstageDisplay.dll')
if ($FirstPartyE1Doctor) { $archiveNames += @($doctorPins.Keys) }
$archivePath = (Resolve-Path -LiteralPath $Archive).ProviderPath
$zipFile = [IO.File]::OpenRead($archivePath)
try { $archiveBytes = Read-BoundedBytes $zipFile (96MB) }
finally { $zipFile.Dispose() }
if ((Get-Sha256 $archiveBytes) -ine $ArchiveSha256) { throw 'Archive failed the host SHA-256 pin.' }

Add-Type -AssemblyName System.IO.Compression
$zipStream = [IO.MemoryStream]::new($archiveBytes, $false)
$zip = [IO.Compression.ZipArchive]::new($zipStream, [IO.Compression.ZipArchiveMode]::Read)
try {
    if ($zip.Entries.Count -ne $archiveNames.Count) { throw 'Unexpected number of archive entries.' }
    $payload = @{}
    $pins = @{}
    foreach ($entry in $zip.Entries) {
        if ($entry.FullName -cnotin $archiveNames -or $payload.ContainsKey($entry.FullName) -or
            $entry.Length -le 0 -or $entry.Length -gt 32MB) {
            throw 'Unexpected, duplicate or oversized archive entry.'
        }
        $stream = $entry.Open()
        try { $bytes = Read-BoundedBytes $stream $entry.Length }
        finally { $stream.Dispose() }
        if ($bytes.Length -ne $entry.Length) { throw 'Archive entry length mismatch.' }
        $payload[$entry.FullName] = $bytes
        $pins[$entry.FullName] = Get-Sha256 $bytes
        if ($FirstPartyE1Doctor -and $doctorPins.Contains($entry.FullName) -and
            $pins[$entry.FullName] -ine $doctorPins[$entry.FullName]) {
            throw "Doctor executable did not match the sealed 99e0d9b ARM64 pin: $($entry.FullName)."
        }
    }
} finally { $zip.Dispose(); $zipStream.Dispose() }

$acl = [Security.AccessControl.DirectorySecurity]::new()
$acl.SetOwner([Security.Principal.SecurityIdentifier]::new($trustedOwners[1]))
$acl.SetAccessRuleProtection($true, $false)
foreach ($sid in $trustedOwners[0], $trustedOwners[1], 'S-1-5-32-545') {
    $access = if ($sid -eq 'S-1-5-32-545') { 'ReadAndExecute' } else { 'FullControl' }
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        [Security.Principal.SecurityIdentifier]::new($sid), $access, 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
}
[IO.Directory]::CreateDirectory($bundle, $acl) | Out-Null
Assert-TrustedDirectory ([IO.DirectoryInfo]::new($bundle)) $false
foreach ($name in $archiveNames) {
    $destination = Join-Path $bundle $name
    Save-ProtectedBytes $destination $payload[$name]
    if ((Get-FileHash -LiteralPath $destination).Hash -ine $pins[$name]) {
        throw "Protected input did not round-trip: $name."
    }
}
$compileTemp = Join-Path $bundle 'compile-temp'
[IO.Directory]::CreateDirectory($compileTemp, $acl) | Out-Null
$env:TEMP = $compileTemp
$env:TMP = $compileTemp

$entryArgs = @{
    TrustedBundle = $bundle; PinnedInputs = $pins; ArchiveSha256 = $ArchiveSha256
    RunDirectory = $run.FullName; KitRoot = $KitRoot; KitVersion = $KitVersion
    ExpectedSignToolSha256 = $ExpectedSignToolSha256; ExpectedInf2CatSha256 = $ExpectedInf2CatSha256
    ExpectedComputerName = $ExpectedComputerName; ExpectedMachineGuid = $ExpectedMachineGuid
    ExpectedMacAddress = $ExpectedMacAddress; TaskWaitSeconds = $TaskWaitSeconds
    FirstPartyE1 = $FirstPartyE1; FirstPartyE1Doctor = $FirstPartyE1Doctor
}
$entryScript = Join-Path $bundle 'Invoke-ArmE2.ps1'
& $entryScript @entryArgs
