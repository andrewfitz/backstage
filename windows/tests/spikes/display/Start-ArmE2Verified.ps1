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
    [switch]$X64FirstPartyE1,
    [switch]$X64Q35LeaseOnly,
    [ValidatePattern('^[0-9a-f]{64}$')][string]$X64ToolManifestSha256,
    [ValidatePattern('^[0-9a-f]{64}$')][string]$X64Q35ProofSha256,
    [switch]$FirstPartyE1Doctor,
    [switch]$E3Cursor,
    [switch]$E8PreShow,
    [string]$E3Archive,
    [string]$E3FocusArchive,
    [ValidateSet(1, 2, 10000)][int]$E3FocusTrials = 1,
    [ValidatePattern('^[0-9a-f]{64}$')][string]$E3FocusArchiveSha256,
    [guid]$E3VmUuid,
    [string]$E3QemuName,
    [int]$E3LauncherPid,
    [string]$E3SealKey,
    [int[]]$E3CrossDelta,
    [int[]]$E3FocusOrigin,
    [int[]]$E3PrimaryBounds,
    [int[]]$E3SlotBounds,
    [ValidateSet('same-output', 'lease-edge', 'lease-edge-setup', 'lease-edge-guarded-reset', 'lease-edge-64-guarded-reset')][string]$E3CalibrationMode,
    [int[]]$E3ExpectedDisplacement,
    [int]$E3MaximumPhysicalDelta,
    [ValidateSet('cursor-repeat-baseline-1', 'cursor-repeat-guarded-smoke-2', 'cursor-repeat-guarded')][string]$E3PilotMode,
    [string]$E3PilotGrant,
    [ValidatePattern('^[1-9][0-9]{4}\.(0|[1-9][0-9]{0,8})$')][string]$E3PilotWindowsBuild,
    [ValidateScript({ $_ -eq 0 -or ($_ -ge 30 -and $_ -le 600) })][int]$ScaleSettingsSeconds = 0
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($X64Q35LeaseOnly -and (-not $X64FirstPartyE1 -or -not $X64Q35ProofSha256)) {
    throw 'The lease-only trial requires stock-policy x64 E1 and the independent Q35 proof.'
}
if (($X64ToolManifestSha256 -or $X64Q35ProofSha256) -and -not $X64FirstPartyE1) {
    throw 'Sealed x64 tools and the independent Q35 proof require the stock-policy x64 trial.'
}
if ($X64FirstPartyE1) {
    if ($FirstPartyE1 -or $FirstPartyE1Doctor -or $E3Cursor -or $E3FocusArchive -or $E8PreShow) {
        throw 'Select the stock-policy x64 first-party E1 exercise by itself.'
    }
    $FirstPartyE1 = $true
}
if ($FirstPartyE1Doctor -and -not $FirstPartyE1) { throw 'FirstPartyE1Doctor requires FirstPartyE1.' }
if (($FirstPartyE1 -and ($E3Cursor -or $E3FocusArchive)) -or ($E3Cursor -and $E3FocusArchive)) {
    throw 'Select only one protected first-party E1 or E3 exercise.'
}
if ($E8PreShow -and ($FirstPartyE1 -or $E3Cursor -or $E3FocusArchive)) { throw 'Select the protected E8 fixture separately.' }
if ($ScaleSettingsSeconds -gt 0) {
    if ($FirstPartyE1 -or $FirstPartyE1Doctor -or $E3Cursor -or $E3FocusArchive -or $E8PreShow) {
        throw 'Select the protected Settings scale trial separately.'
    }
    if ($TaskWaitSeconds -lt $ScaleSettingsSeconds + 90) {
        throw 'The console task deadline needs 90 seconds beyond the Settings observation window.'
    }
}
if (-not $E3Cursor -and @($PSBoundParameters.Keys | Where-Object {
    $_ -like 'E3*' -and $_ -notin @('E3Cursor', 'E3FocusArchive', 'E3FocusTrials', 'E3FocusArchiveSha256')
}).Count) {
    throw 'E3 pins require the separate E3Cursor exercise.'
}
if (!$E3FocusArchive -and ($PSBoundParameters.ContainsKey('E3FocusTrials') -or $E3FocusArchiveSha256)) {
    throw 'Focus count and digest require the exact protected focus archive.'
}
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
$knownModel = $computer.Model -match 'QEMU|UTM|Virtual Machine' -or
    ($X64FirstPartyE1 -and $computer.Manufacturer -ceq 'QEMU' -and
        $computer.Model -ceq 'Standard PC (Q35 + ICH9, 2009)')
if ($nics.Count -ne 1 -or $computer.Manufacturer -notmatch 'QEMU|UTM|Apple' -or
    -not $knownModel -or $os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 26100) {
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
if ($X64FirstPartyE1) {
    $archiveNames += @('Install-BackstageDisplayX64.ps1', 'Test-BackstageDisplayX64Package.ps1',
        'WindowsTestContext.ps1', 'IddSample.Trust.ps1', 'IddSample.CertificateStore.cs',
        'backstage-driver-setup-local.exe')
}
if ($X64Q35ProofSha256) { $archiveNames += 'q35-console-proof.json' }
if ($FirstPartyE1Doctor) { $archiveNames += @($doctorPins.Keys) }
if ($E8PreShow) { $archiveNames += @('e8-launch.exe', 'e8-fixture.exe', 'backstage_fixture_hook.dll') }
Add-Type -AssemblyName System.IO.Compression
function Read-PinnedArchive([string]$Path, [string]$Hash, [string[]]$Names) {
    $archivePath = (Resolve-Path -LiteralPath $Path).ProviderPath
    $zipFile = [IO.File]::OpenRead($archivePath)
    try { $archiveBytes = Read-BoundedBytes $zipFile (96MB) }
    finally { $zipFile.Dispose() }
    if ((Get-Sha256 $archiveBytes) -ine $Hash) { throw 'Archive failed its SHA-256 pin.' }
    $zipStream = [IO.MemoryStream]::new($archiveBytes, $false)
    $zip = [IO.Compression.ZipArchive]::new($zipStream, [IO.Compression.ZipArchiveMode]::Read)
    try {
        if ($zip.Entries.Count -ne $Names.Count) { throw 'Unexpected number of archive entries.' }
        $payload = @{}
        $pins = @{}
        foreach ($entry in $zip.Entries) {
            if ($entry.FullName -cnotin $Names -or $payload.ContainsKey($entry.FullName) -or
                $entry.Length -le 0 -or $entry.Length -gt 32MB) {
                throw 'Unexpected, duplicate or oversized archive entry.'
            }
            $stream = $entry.Open()
            try { $bytes = Read-BoundedBytes $stream $entry.Length }
            finally { $stream.Dispose() }
            if ($bytes.Length -ne $entry.Length) { throw 'Archive entry length mismatch.' }
            $payload[$entry.FullName] = $bytes
            $pins[$entry.FullName] = Get-Sha256 $bytes
        }
        return @{ payload = $payload; pins = $pins }
    } finally { $zip.Dispose(); $zipStream.Dispose() }
}

function Assert-PinnedRuntime(
    [string]$Runtime,
    [string]$ManifestHash,
    [string[]]$RequiredFiles = @('python.exe', 'python315._pth')
) {
    $root = [IO.DirectoryInfo]::new($Runtime)
    $directories = [Collections.Generic.Stack[IO.DirectoryInfo]]::new()
    for ($ancestor = $root; $ancestor; $ancestor = $ancestor.Parent) { $directories.Push($ancestor) }
    while ($directories.Count) {
        $ancestor = $directories.Pop()
        Assert-TrustedDirectory $ancestor ($null -eq $ancestor.Parent)
    }
    $manifest = Join-Path $root.FullName 'BUNDLE-SHA256SUMS'
    Assert-TrustedFile $manifest
    if ((Get-FileHash -LiteralPath $manifest).Hash -ine $ManifestHash) {
        throw 'The runtime manifest differs from the approved native package.'
    }
    $files = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::OrdinalIgnoreCase)
    $folders = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($line in (Get-Content -LiteralPath $manifest)) {
        if ($line -cnotmatch '^([0-9a-f]{64})  ([A-Za-z0-9_-][A-Za-z0-9_.-]*(?:/[A-Za-z0-9_-][A-Za-z0-9_.-]*)*)$') {
            throw 'Malformed native runtime manifest entry.'
        }
        $hash = $Matches[1]
        $relative = $Matches[2]
        $parts = $relative.Split('/')
        if ($relative -ieq 'BUNDLE-SHA256SUMS' -or $files.ContainsKey($relative) -or
            @($parts | Where-Object { $_.EndsWith('.') }).Count) {
            throw 'Invalid or duplicate native runtime manifest entry.'
        }
        $files.Add($relative, $hash)
        for ($index = $relative.LastIndexOf('/'); $index -gt 0; $index = $parent.LastIndexOf('/')) {
            $parent = $relative.Substring(0, $index)
            [void]$folders.Add($parent)
        }
    }
    foreach ($required in $RequiredFiles) {
        if (!$files.ContainsKey($required)) { throw "The native runtime manifest lacks $required." }
    }

    $directories.Push($root)
    while ($directories.Count) {
        foreach ($item in (Get-ChildItem -LiteralPath $directories.Pop().FullName -Force)) {
            $relative = $item.FullName.Substring($root.FullName.Length + 1).Replace('\', '/')
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "The native runtime contains a reparse point: $relative."
            }
            if ($item.PSIsContainer) {
                if (!$folders.Remove($relative)) { throw "Unexpected native runtime directory: $relative." }
                Assert-TrustedDirectory ([IO.DirectoryInfo]$item) $false
                $directories.Push($item)
            } elseif ($relative -ine 'BUNDLE-SHA256SUMS') {
                if (!$files.ContainsKey($relative)) { throw "Unexpected native runtime file: $relative." }
                Assert-TrustedFile $item.FullName
                if ((Get-FileHash -LiteralPath $item.FullName).Hash -ine $files[$relative]) {
                    throw "Native runtime file differs from its approved hash: $relative."
                }
                [void]$files.Remove($relative)
            }
        }
    }
    if ($files.Count -or $folders.Count) { throw 'The native runtime is missing manifest members.' }
}

if ($X64ToolManifestSha256) {
    Assert-PinnedRuntime $KitRoot $X64ToolManifestSha256 @('x64/SignTool.exe', 'x86/Inf2Cat.exe')
}
$main = Read-PinnedArchive $Archive $ArchiveSha256 $archiveNames
if ($X64Q35ProofSha256 -and $main.pins['q35-console-proof.json'] -ine $X64Q35ProofSha256) {
    throw 'The Q35 console proof differs from its independently supplied pin.'
}
if ($FirstPartyE1Doctor) {
    foreach ($name in $doctorPins.Keys) {
        if ($main.pins[$name] -ine $doctorPins[$name]) {
            throw "Doctor executable did not match the sealed 99e0d9b ARM64 pin: $name."
        }
    }
}
$e3 = $null
$wideEdge = $E3CalibrationMode -ceq 'lease-edge-64-guarded-reset'
$fullCursor = $E3PilotMode -ceq 'cursor-repeat-guarded'
if ($E3PilotMode) {
    if (!$E3Cursor -or !$wideEdge -or $E3SealKey -or !$E3PilotWindowsBuild -or ![IO.Path]::IsPathRooted($E3PilotGrant)) {
        throw 'The E3 repeat pilot requires the wide owned lease and independent one-use transport pins.'
    }
    $ubr = Get-ItemPropertyValue -Path 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -Name UBR
    if ("$($os.BuildNumber).$ubr" -cne $E3PilotWindowsBuild) { throw 'Unexpected Windows servicing build for E3.' }
    $grantPath = [IO.FileInfo]::new($E3PilotGrant)
    $grantPhase = switch -CaseSensitive ($E3PilotMode) {
        'cursor-repeat-baseline-1' { 'baseline' }
        'cursor-repeat-guarded-smoke-2' { 'guarded-smoke' }
        'cursor-repeat-guarded' { 'guarded' }
    }
    if ($grantPath.Directory.Parent.FullName -ine $programFiles.FullName -or
        $grantPath.Name -cnotmatch "^e3-pilot-$grantPhase-[a-z0-9-]{1,48}\.json$") {
        throw 'The phase-specific E3 repeat grant must be staged in the protected Program Files launcher directory.'
    }
    Assert-TrustedFile $grantPath.FullName
    for ($ancestor = $grantPath.Directory; $ancestor; $ancestor = $ancestor.Parent) {
        Assert-TrustedDirectory $ancestor ($ancestor.FullName -ieq $programFiles.FullName -or !$ancestor.Parent)
    }
    $grantStream = [IO.File]::OpenRead($grantPath.FullName)
    try { $grantBytes = Read-BoundedBytes $grantStream 512 }
    finally { $grantStream.Dispose() }
    $grant = [Text.Encoding]::ASCII.GetString($grantBytes) | ConvertFrom-Json
    $grantFields = @($grant.PSObject.Properties.Name)
    if ($grantFields.Count -ne 3 -or
        @('loopbackKey', 'operatorNonce', 'rawMouseDeviceSha256' | Where-Object { $_ -cnotin $grantFields }).Count -or
        $grant.loopbackKey -isnot [string] -or $grant.loopbackKey -cnotmatch '^[0-9a-f]{64}$' -or
        $grant.loopbackKey -ceq ('0' * 64) -or
        $grant.operatorNonce -isnot [string] -or $grant.operatorNonce -cnotmatch '^[0-9a-f]{32}$' -or
        $grant.operatorNonce -ceq ('0' * 32) -or
        $grant.rawMouseDeviceSha256 -isnot [string] -or $grant.rawMouseDeviceSha256 -cnotmatch '^[0-9a-f]{64}$' -or
        $grant.rawMouseDeviceSha256 -ceq ('0' * 64)) {
        throw 'The E3 repeat grant requires one transport key, one operator nonce, and the independent RawInput pin.'
    }
} elseif ($E3PilotGrant -or $E3PilotWindowsBuild) {
    throw 'The E3 repeat grant and build pin require an explicit pilot mode.'
}
$ownedSetup = $wideEdge -or $E3CalibrationMode -cin @('lease-edge-setup', 'lease-edge-guarded-reset')
if (($E3CalibrationMode -and !$E3Cursor) -or
    ($E3ExpectedDisplacement -and $E3CalibrationMode -cne 'lease-edge') -or
    ($E3MaximumPhysicalDelta -and !$ownedSetup)) {
    throw 'A separately pinned E3 calibration exercise is required for these inputs.'
}
if ($E3Cursor) {
    $maxRawStep = if ($E3CalibrationMode) { 16 } else { 1 }
    if (!$E3Archive -or $E3VmUuid -eq [guid]::Empty -or $E3LauncherPid -le 0 -or
        $E3QemuName -cnotmatch '^backstage-e3-[0-9a-f]{12}$' -or
        (!$E3PilotMode -and ($E3SealKey -cnotmatch '^[0-9a-f]{64}$' -or $E3SealKey -eq ('0' * 64))) -or
        @($E3CrossDelta).Count -ne 2 -or @($E3CrossDelta | Where-Object { $_ -ne 0 }).Count -ne 1 -or
        ($E3CrossDelta | Where-Object { [Math]::Abs([long]$_) -gt $maxRawStep }) -or
        @($E3FocusOrigin).Count -ne 2 -or @($E3PrimaryBounds).Count -ne 4 -or
        @($E3SlotBounds).Count -ne 4 -or $E3PrimaryBounds[2] -le 0 -or $E3PrimaryBounds[3] -le 0 -or
        $E3SlotBounds[2] -ne 1920 -or $E3SlotBounds[3] -ne 1080 -or
        $TaskWaitSeconds -lt 125 -or $TaskWaitSeconds -gt 180) {
        throw 'Expected exact E3 clone, monitor, topology, secret, and small relative pointer pins.'
    }
    $e3Names = @('backstage-display-probe.exe', 'guard-observe.exe', 'events.exe', 'keys.exe',
        'e8-launch.exe', 'e8-fixture.exe', 'run_e3_cursor.py')
    $e3ArchiveHash = 'e02cb456462858d90c893ea0bd2c2745a331f56504f6d6c05d789dbe463c75b0'
    if ($E3CalibrationMode) {
        if ($E3CalibrationMode -ceq 'lease-edge') {
            if (@($E3ExpectedDisplacement).Count -ne 2 -or
                @($E3ExpectedDisplacement | Where-Object { $_ -ne 0 }).Count -ne 1 -or
                ($E3ExpectedDisplacement | Where-Object { [Math]::Abs([long]$_) -gt 64 }) -or
                [Math]::Sign($E3ExpectedDisplacement[0]) -ne [Math]::Sign($E3CrossDelta[0]) -or
                [Math]::Sign($E3ExpectedDisplacement[1]) -ne [Math]::Sign($E3CrossDelta[1])) {
                throw 'Edge calibration requires the previously measured physical displacement.'
            }
        }
        $e3Names += 'run_e3_calibration.py'
        $e3ArchiveHash = 'cd9a6e3d69027edad7ca43283e1d07e95f3193e7bdc791fefa7433c41934c808'
        if ($ownedSetup) {
            $originY = if ($wideEdge) { 32 } else { 0 }
            if ($E3FocusOrigin[0] -ne 0 -or $E3FocusOrigin[1] -ne $originY -or
                $E3CrossDelta[0] -ne -8 -or $E3CrossDelta[1] -ne 0 -or
                $E3MaximumPhysicalDelta -lt 1 -or $E3MaximumPhysicalDelta -gt 16) {
                throw 'Owned edge setup requires the exact origin, movement vector and physical bound.'
            }
            $e3Names += 'run_e3_setup_trial.py'
            $e3ArchiveHash = '901e50fb7dce8d1e23163d6220c82096ebccf71bab3d2fa2382d00b4f58a8641'
            if ($wideEdge) {
                if (($E3PrimaryBounds -join ',') -cne '0,0,1024,768' -or
                    ($E3SlotBounds -join ',') -cne '-1920,-1016,1920,1080' -or $E3MaximumPhysicalDelta -ne 16) {
                    throw 'The 64-pixel diagnostic requires its exact independent topology and motion pins.'
                }
                $e3ArchiveHash = 'd28c6944ca34ba61aa094ae04aa68459943ff5cbe3746b084e8ff1670a860b66'
            }
        }
    }
    if ($E3PilotMode) {
        $e3Names += @('run_e3_cursor_repeat.py', 'e3_loopback_guest.py')
        $e3ArchiveHash = '__E3_PILOT_WORKER_SHA256__'
        if ($e3ArchiveHash -cnotmatch '^[0-9a-f]{64}$') { throw 'Seal the exact E3 pilot worker archive before staging.' }
    }
    if ($fullCursor) {
        $e3Names += 'e3_repeat_streams.py'
        $e3ArchiveHash = '__E3_FULL_WORKER_SHA256__'
    }
    $e3 = Read-PinnedArchive $E3Archive $e3ArchiveHash $e3Names
    $e3Stage = Join-Path $programFiles.FullName ($run.Name -ireplace '^Backstage-E2-', 'Backstage-E3-')
    if (Test-Path -LiteralPath $e3Stage) { throw 'Expected a fresh E3 stage.' }
    $runtime = Join-Path $programFiles.FullName 'BackstageNative266ea5d\python'
    Assert-PinnedRuntime $runtime 'b9a797d73f5775ff485160e08ef86bc7d2c9e0543a51220835e17db9ac5d50dd'
    $e3Pin = @{
        stage = $e3Stage; python = (Join-Path $runtime 'python.exe'); inputs = $e3.pins
        archiveSha256 = $e3ArchiveHash; vmUuid = $E3VmUuid.ToString('D'); qemuName = $E3QemuName
        launcherPid = $E3LauncherPid; sealKey = $E3SealKey; crossDelta = $E3CrossDelta
        focusOrigin = $E3FocusOrigin; primaryBounds = $E3PrimaryBounds; slotBounds = $E3SlotBounds
        calibrationMode = $E3CalibrationMode; expectedDisplacement = $E3ExpectedDisplacement
        maximumPhysicalDelta = $E3MaximumPhysicalDelta
    }
    if ($E3PilotMode) {
        $loopbackPort = switch -CaseSensitive ($E3PilotMode) {
            'cursor-repeat-baseline-1' { 54231 }
            'cursor-repeat-guarded-smoke-2' { 54232 }
            'cursor-repeat-guarded' { 54233 }
        }
        $e3Pin.pilot = @{
            repeatMode = $E3PilotMode
            loopbackKey = $grant.loopbackKey
            operatorNonce = $grant.operatorNonce
            loopbackPort = $loopbackPort
            rawMouseDeviceSha256 = $grant.rawMouseDeviceSha256
            windowsBuild = $E3PilotWindowsBuild
        }
    }
}

if ($E3FocusArchive) {
    if (($E3FocusTrials -eq 10000 -and $TaskWaitSeconds -ne 1200) -or
        ($E3FocusTrials -ne 10000 -and ($TaskWaitSeconds -lt 125 -or $TaskWaitSeconds -gt 180))) {
        throw 'Expected the fixed long-trial cutoff or a 125-180 second focus commissioning cutoff.'
    }
    $version = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    if ([string]$version.CurrentBuildNumber -cne '26100' -or [int]$version.UBR -ne 9974) {
        throw 'This sealed focus probe requires ARM64 Windows 26100.9974.'
    }
    $e3Names = @('backstage-display-probe.exe', 'events.exe', 'keys.exe', 'e8-launch.exe',
        'e8-fixture.exe', 'run_e3_cursor.py', 'check_e3_focus_control.py', 'run_e3_focus_control.py')
    $e3ArchiveHash = '1f8ed513656c240fd218d488d2c6a18a053facca1477f6ce818def0b9c60a025'
    if ($E3FocusTrials -ne 1 -and !$E3FocusArchiveSha256) {
        throw 'Repeated focus requires an independently sealed worker digest.'
    }
    if ($E3FocusArchiveSha256) { $e3ArchiveHash = $E3FocusArchiveSha256 }
    $e3 = Read-PinnedArchive $E3FocusArchive $e3ArchiveHash $e3Names
    $e3Stage = Join-Path $programFiles.FullName ($run.Name -ireplace '^Backstage-E2-', 'Backstage-E3-')
    if (Test-Path -LiteralPath $e3Stage) { throw 'Expected a fresh E3 focus stage.' }
    $runtime = Join-Path $programFiles.FullName 'BackstageNative266ea5d\python'
    Assert-PinnedRuntime $runtime 'b9a797d73f5775ff485160e08ef86bc7d2c9e0543a51220835e17db9ac5d50dd'
    $e3FocusPin = @{
        stage = $e3Stage; python = (Join-Path $runtime 'python.exe'); inputs = $e3.pins
        archiveSha256 = $e3ArchiveHash; trials = $E3FocusTrials
    }
}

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
    Save-ProtectedBytes $destination $main.payload[$name]
    if ((Get-FileHash -LiteralPath $destination).Hash -ine $main.pins[$name]) {
        throw "Protected input did not round-trip: $name."
    }
}
if ($E3Cursor -or $E3FocusArchive) {
    [IO.Directory]::CreateDirectory($e3Stage, $acl) | Out-Null
    Assert-TrustedDirectory ([IO.DirectoryInfo]::new($e3Stage)) $false
    foreach ($name in $e3Names) {
        $destination = Join-Path $e3Stage $name
        Save-ProtectedBytes $destination $e3.payload[$name]
        if ((Get-FileHash -LiteralPath $destination).Hash -ine $e3.pins[$name]) {
            throw "E3 protected input did not round-trip: $name."
        }
    }
}
$compileTemp = Join-Path $bundle 'compile-temp'
[IO.Directory]::CreateDirectory($compileTemp, $acl) | Out-Null
$env:TEMP = $compileTemp
$env:TMP = $compileTemp

$entryArgs = @{
    TrustedBundle = $bundle; PinnedInputs = $main.pins; ArchiveSha256 = $ArchiveSha256
    RunDirectory = $run.FullName; KitRoot = $KitRoot; KitVersion = $KitVersion
    ExpectedSignToolSha256 = $ExpectedSignToolSha256; ExpectedInf2CatSha256 = $ExpectedInf2CatSha256
    ExpectedComputerName = $ExpectedComputerName; ExpectedMachineGuid = $ExpectedMachineGuid
    ExpectedMacAddress = $ExpectedMacAddress; TaskWaitSeconds = $TaskWaitSeconds
    FirstPartyE1 = $FirstPartyE1; FirstPartyE1Doctor = $FirstPartyE1Doctor
    E8PreShow = $E8PreShow; X64FirstPartyE1 = $X64FirstPartyE1; X64Q35LeaseOnly = $X64Q35LeaseOnly
}
if ($E3Cursor) { $entryArgs.E3CursorPin = $e3Pin }
if ($E3FocusArchive) { $entryArgs.E3FocusPin = $e3FocusPin }
if ($X64ToolManifestSha256) { $entryArgs.X64ToolManifestSha256 = $X64ToolManifestSha256 }
if ($X64Q35ProofSha256) { $entryArgs.X64Q35ProofSha256 = $X64Q35ProofSha256 }
if ($ScaleSettingsSeconds -gt 0) { $entryArgs.ScaleSettingsSeconds = $ScaleSettingsSeconds }
$entryScript = Join-Path $bundle 'Invoke-ArmE2.ps1'
& $entryScript @entryArgs
