#Requires -Version 5.1
#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$RunDirectory,
    [Parameter(Mandatory)][ValidateSet('Ready', 'Status', 'Joined', 'Diagnostic', 'Manifest', 'Chunk')][string]$Mode,
    [Parameter(Mandatory)][ValidateSet('baseline', 'guarded-smoke', 'guarded')][string]$Phase,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{32}$')][string]$OperatorNonce,
    [string]$Role,
    [long]$Offset,
    [string]$ManifestSha256
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$chunkBytes = 256KB
if (($Phase -ceq 'guarded' -and $Mode -cin 'Joined', 'Diagnostic') -or
    ($Phase -cne 'guarded' -and $Mode -cin 'Manifest', 'Chunk')) {
    throw 'Use the guarded manifest and chunk modes only for complete full cursor evidence.'
}
if ($Mode -ceq 'Chunk') {
    if (!$Role -or $ManifestSha256 -cnotmatch '^[0-9a-f]{64}$' -or !$PSBoundParameters.ContainsKey('Offset') -or
        $Offset -lt 0 -or $Offset % $chunkBytes) { throw 'Expected a pinned manifest and an aligned chunk offset.' }
} elseif ($PSBoundParameters.ContainsKey('Role') -or $PSBoundParameters.ContainsKey('Offset') -or
    $PSBoundParameters.ContainsKey('ManifestSha256')) {
    throw 'Chunk parameters require Chunk mode.'
}
$run = [IO.DirectoryInfo]::new($RunDirectory)
if ($run.Parent.FullName -ine [Environment]::GetFolderPath('ProgramFiles') -or
    $run.Name -cnotmatch '^Backstage-E2-e3-pilot-[a-z0-9-]{1,48}$') {
    throw 'Expected the protected E3 pilot run directory.'
}

function Assert-RegularPath([IO.FileSystemInfo]$Item) {
    if (!$Item.Exists -or ($Item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Expected a regular pilot file or directory.'
    }
    $ancestor = if ($Item -is [IO.FileInfo]) { $Item.Directory } else { $Item.Parent }
    while ($ancestor) {
        if ($ancestor.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'Pilot copyout refuses reparse points.'
        }
        $ancestor = $ancestor.Parent
    }
}

function Assert-TrustedDirectory([IO.DirectoryInfo]$Directory, [bool]$AllowCreateDirectory) {
    Assert-RegularPath $Directory
    $trustedOwners = @('S-1-5-18', 'S-1-5-32-544',
        'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
    $security = $Directory.GetAccessControl()
    if ($security.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trustedOwners) {
        throw 'Pilot copyout compiler directory has an untrusted owner.'
    }
    $unsafe = [Security.AccessControl.FileSystemRights]'Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership,WriteAttributes,WriteExtendedAttributes,CreateFiles'
    if (!$AllowCreateDirectory) {
        $unsafe = $unsafe -bor [Security.AccessControl.FileSystemRights]::CreateDirectories
    }
    foreach ($rule in $security.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq 'Allow' -and $rule.IdentityReference.Value -notin $trustedOwners -and
            !($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
            ([int64]$rule.FileSystemRights -band ([int64]$unsafe -bor 0x50000000))) {
            throw 'Pilot copyout compiler directory permits an untrusted writer.'
        }
    }
}

Assert-RegularPath $run
$protected = [IO.DirectoryInfo]::new((Join-Path $run.FullName 'protected'))
for ($ancestor = $protected; $ancestor; $ancestor = $ancestor.Parent) {
    Assert-TrustedDirectory $ancestor ($ancestor.FullName -ieq $run.Parent.FullName -or !$ancestor.Parent)
}
$savedTemp, $savedTmp = $env:TEMP, $env:TMP
$env:TEMP = $env:TMP = $protected.FullName
try {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public static class E3PilotCopyout {
    [StructLayout(LayoutKind.Sequential)]
    private struct FileInfo {
        public uint Attributes;
        public System.Runtime.InteropServices.ComTypes.FILETIME Created, Accessed, Written;
        public uint Volume, SizeHigh, SizeLow, Links, IndexHigh, IndexLow;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern uint GetFinalPathNameByHandle(SafeFileHandle file, StringBuilder path, uint capacity, uint flags);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetFileInformationByHandle(SafeFileHandle file, out FileInfo info);

    private static FileInfo RegularFile(SafeFileHandle file) {
        FileInfo info;
        if (!GetFileInformationByHandle(file, out info)) throw new Win32Exception();
        if (info.Links != 1 || (info.Attributes & (0x10 | 0x400)) != 0)
            throw new InvalidOperationException("Expected a single-link regular pilot file.");
        return info;
    }

    public static string Identity(SafeFileHandle file) {
        FileInfo info = RegularFile(file);
        return String.Join(":", new uint[] { info.Volume, info.IndexHigh, info.IndexLow, info.SizeHigh, info.SizeLow,
            unchecked((uint)info.Written.dwHighDateTime), unchecked((uint)info.Written.dwLowDateTime) });
    }

    public static string FinalPath(SafeFileHandle file) {
        RegularFile(file);
        var path = new StringBuilder(32768);
        uint length = GetFinalPathNameByHandle(file, path, (uint)path.Capacity, 0);
        if (length == 0 || length >= path.Capacity) throw new Win32Exception();
        return path.ToString();
    }
}
'@
} finally {
    $env:TEMP = $savedTemp
    $env:TMP = $savedTmp
}

function Read-Exact([string]$Relative, [int]$Limit) {
    $file = [IO.FileInfo]::new((Join-Path $run.FullName $Relative))
    Assert-RegularPath $file
    $stream = [IO.File]::Open($file.FullName, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        if ([E3PilotCopyout]::FinalPath($stream.SafeFileHandle) -ine ('\\?\' + $file.FullName) -or
            $stream.Length -le 0 -or $stream.Length -gt $Limit) {
            throw 'Pilot copyout file changed path or exceeded its bound.'
        }
        $bytes = [byte[]]::new([int]$stream.Length)
        $offset = 0
        while ($offset -lt $bytes.Length) {
            $used = $stream.Read($bytes, $offset, $bytes.Length - $offset)
            if (!$used) { throw 'Pilot file ended before its declared length.' }
            $offset += $used
        }
        if ($stream.ReadByte() -ne -1) { throw 'Pilot file grew during copyout.' }
        return ,$bytes
    } finally { $stream.Dispose() }
}

function Read-Json([byte[]]$Bytes) {
    return [Text.Encoding]::UTF8.GetString($Bytes).TrimStart([char]0xfeff) | ConvertFrom-Json
}

function Get-CopyoutSha256([byte[]]$Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($sha.ComputeHash($Bytes)).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
}

function Read-GuardedChunk([string]$Relative, [long]$Size, [long]$Start, [int]$Count) {
    $file = [IO.FileInfo]::new((Join-Path $run.FullName $Relative))
    Assert-RegularPath $file
    $stream = [IO.File]::Open($file.FullName, 'Open', 'Read', 'Read')
    try {
        $handle = $stream.SafeFileHandle
        $finalPath = '\\?\' + $file.FullName
        $identity = [E3PilotCopyout]::Identity($handle)
        if ([E3PilotCopyout]::FinalPath($handle) -ine $finalPath -or $stream.Length -ne $Size) {
            throw 'Guarded evidence file path or declared length changed.'
        }
        $data = [byte[]]::new($Count)
        [void]$stream.Seek($Start, 'Begin')
        $used = 0
        while ($used -lt $Count) {
            $read = $stream.Read($data, $used, $Count - $used)
            if (!$read) { throw 'Guarded evidence ended before the requested chunk.' }
            $used += $read
        }
        Assert-RegularPath ([IO.FileInfo]::new($file.FullName))
        if ([E3PilotCopyout]::Identity($handle) -cne $identity -or
            [E3PilotCopyout]::FinalPath($handle) -ine $finalPath -or $stream.Length -ne $Size) {
            throw 'Guarded evidence file changed while reading the chunk.'
        }
        return ,$data
    } finally { $stream.Dispose() }
}

function Write-GuardedEvidence([byte[]]$ReportBytes, $Report) {
    $joined = $Report.console.Exercise
    $cursor = $joined.e3Cursor
    $measurement = $cursor.measurement
    if ($Report.phase -cne 'complete' -or $Report.ok -isnot [bool] -or !$Report.ok -or
        $Report.exerciseProcessExit -cne 'verified' -or $Report.nativeProcessExit -cne 'verified' -or
        @($Report.cleanupErrors).Count -or $Report.runId -cnotmatch '^[0-9a-f]{32}$' -or
        $joined.e3PilotRecoveryRequired -isnot [bool] -or $joined.e3PilotRecoveryRequired -or
        $joined.childrenJoined -isnot [bool] -or !$joined.childrenJoined -or $Report.consoleTaskExit.Exercise -ne 0x2E21 -or
        $cursor.mode -cne 'cursor-repeat-guarded' -or $cursor.operatorNonce -cne $OperatorNonce -or
        $measurement.cursorRepeatComplete -isnot [bool] -or !$measurement.cursorRepeatComplete -or
        $measurement.leaseRestored -isnot [bool] -or !$measurement.leaseRestored -or
        $measurement.allChildrenJoined -isnot [bool] -or !$measurement.allChildrenJoined -or
        $measurement.identity.phase -cne 'guarded' -or $measurement.identity.trials -ne 10000 -or
        $measurement.identity.runNonce -cnotmatch '^[0-9a-f]{32}$') {
        throw 'Full cursor evidence requires a successful protected console join and verified teardown.'
    }

    $resultBytes = Read-Exact ($prefix + 'result.json') 64KB
    if ((Get-CopyoutSha256 $resultBytes) -cne $cursor.resultSha256) { throw 'Full cursor signed result changed after console join.' }
    $readyBytes = Read-Exact ($prefix + 'loopback-ready.json') 8KB
    $ready = Read-Json $readyBytes
    if ($ready.operatorNonce -cne $OperatorNonce -or $ready.port -ne 54233 -or
        $ready.identity.phase -cne 'guarded' -or $ready.identity.trials -ne 10000 -or
        $ready.identity.runNonce -cne $measurement.identity.runNonce -or
        $ready.signature -cnotmatch '^[0-9a-f]{64}$') { throw 'Full cursor readiness changed after console join.' }

    $metadata = [ordered]@{ 'protected-result.json' = $ReportBytes; 'result.json' = $resultBytes; 'loopback-ready.json' = $readyBytes }
    $files = [ordered]@{}
    foreach ($name in $metadata.Keys) {
        $bytes = $metadata[$name]
        $files[$name] = [ordered]@{ role = $name; size = $bytes.Length; records = $null; sha256 = Get-CopyoutSha256 $bytes }
    }
    $limits = [ordered]@{
        'loopback-wire.jsonl' = @(64MB, 40004); 'control.jsonl' = @(28MB, 30006)
        'observer.jsonl' = @(20MB, 20002); 'events.jsonl' = @(10MB, 65536); 'sink.jsonl' = @(4MB, 65536)
        'control.stderr.txt' = @(256KB, 0); 'observer.stderr.txt' = @(256KB, 0)
        'events.stderr.txt' = @(256KB, 0); 'sink.stderr.txt' = @(256KB, 0)
    }
    $streamNames = @($measurement.streams.PSObject.Properties.Name)
    if ($streamNames.Count -ne $limits.Count -or @($streamNames | Where-Object { $_ -cnotin $limits.Keys }).Count) {
        throw 'Unexpected full cursor native stream inventory.'
    }
    $total = 0L
    foreach ($name in $limits.Keys) {
        $item = $measurement.streams.PSObject.Properties[$name].Value
        $countCap = $limits[$name][1]
        if ($item.bytes -isnot [int] -and $item.bytes -isnot [long] -or
            $item.bytes -lt 0 -or $item.bytes -gt $limits[$name][0] -or $item.sha256 -cnotmatch '^[0-9a-f]{64}$' -or
            (!$countCap -and $null -ne $item.records) -or ($countCap -and
                (($item.records -isnot [int] -and $item.records -isnot [long]) -or $item.bytes -le 0 -or
                    $item.records -lt 2 -or $item.records -gt $countCap)) -or
            ($name -ceq 'loopback-wire.jsonl' -and ($item.records -ne 40004 -or $item.sha256 -cne $measurement.transcriptSha256))) {
            throw "Invalid full cursor metadata for $name."
        }
        if (!$item.bytes -and $item.sha256 -cne (Get-CopyoutSha256 ([byte[]]::new(0)))) { throw "Invalid empty stream hash for $name." }
        $total += [long]$item.bytes
        if ($total -gt 128MB) { throw 'Full cursor native stream aggregate exceeded its bound.' }
        if ($Mode -ceq 'Manifest') { [void](Read-GuardedChunk ($prefix + $name) $item.bytes 0 0) }
        $files[$name] = [ordered]@{ role = $name; size = $item.bytes; records = $item.records; sha256 = $item.sha256 }
    }
    $manifest = [ordered]@{
        version = 1; phase = 'guarded'; operatorNonce = $OperatorNonce; runId = $Report.runId
        runNonce = $measurement.identity.runNonce; files = @($files.Values)
    }
    $manifestBytes = [Text.Encoding]::UTF8.GetBytes(($manifest | ConvertTo-Json -Depth 5 -Compress))
    if ($Mode -ceq 'Manifest') {
        [Console]::WriteLine('E3-CURSOR-MANIFEST ' + [Convert]::ToBase64String($manifestBytes))
        return
    }
    if ((Get-CopyoutSha256 $manifestBytes) -cne $ManifestSha256 -or $Role -cnotin $files.Keys -or
        $Offset -ge $files[$Role].size) { throw 'Full cursor chunk differs from the pinned manifest or role bounds.' }
    $count = [int][Math]::Min([long]$chunkBytes, [long]($files[$Role].size - $Offset))
    if ($metadata.Contains($Role)) {
        $data = [byte[]]::new($count)
        [Array]::Copy($metadata[$Role], $Offset, $data, 0L, [long]$count)
    } else {
        $data = Read-GuardedChunk ($prefix + $Role) $files[$Role].size $Offset $count
    }
    $chunk = [ordered]@{ version = 1; manifestSha256 = $ManifestSha256; role = $Role; offset = $Offset
        size = $data.Length; sha256 = Get-CopyoutSha256 $data; base64 = [Convert]::ToBase64String($data) }
    [Console]::WriteLine('E3-CURSOR-CHUNK ' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($chunk | ConvertTo-Json -Depth 3 -Compress))))
}

$files = [ordered]@{}
$prefix = 'console\E3Cursor\'
if ($Mode -ceq 'Ready') {
    $ready = Read-Exact ($prefix + 'loopback-ready.json') 8KB
    $receipt = Read-Json $ready
    $port, $count = switch -CaseSensitive ($Phase) {
        'baseline' { 54231, 1 }
        'guarded-smoke' { 54232, 2 }
        'guarded' { 54233, 10000 }
    }
    if ($receipt.operatorNonce -cne $OperatorNonce -or $receipt.identity.phase -cne $Phase -or
        $receipt.identity.trials -ne $count -or $receipt.port -ne $port -or
        $receipt.signature -cnotmatch '^[0-9a-f]{64}$') { throw 'Pilot readiness does not match the run pins.' }
    $files['loopback-ready.json'] = $ready
} else {
    $protectedReport = Read-Exact 'protected\result.json' 2MB
    $report = Read-Json $protectedReport
    $expectedMode = switch -CaseSensitive ($Phase) {
        'baseline' { 'cursor-repeat-baseline-1' }
        'guarded-smoke' { 'cursor-repeat-guarded-smoke-2' }
        'guarded' { 'cursor-repeat-guarded' }
    }
    if ($report.exercise -cne 'E3Cursor' -or $report.e3PilotMode -cne $expectedMode -or
        $report.e3PilotOperatorNonce -cne $OperatorNonce) { throw 'Protected report does not match the run pins.' }
    if ($Mode -cin 'Manifest', 'Chunk') {
        Write-GuardedEvidence $protectedReport $report
        return
    }
    $files['protected-result.json'] = $protectedReport
    if ($Mode -cin @('Joined', 'Diagnostic')) {
        $joined = $report.console.Exercise
        if ($report.phase -cne 'complete' -or $report.ok -isnot [bool] -or $report.ok -ne ($Mode -ceq 'Joined') -or
            $report.exerciseProcessExit -cne 'verified' -or @($report.cleanupErrors).Count -or
            $joined.e3PilotRecoveryRequired -isnot [bool] -or $joined.e3PilotRecoveryRequired -or
            $joined.e3Cursor.operatorNonce -cne $OperatorNonce -or
            ($Mode -ceq 'Joined' -and !$joined.e3Cursor.measurement.cursorRepeatComplete)) {
            throw 'The protected pilot has not cleanly joined and restored.'
        }
        $allow = [ordered]@{ 'result.json' = 64KB; 'loopback-ready.json' = 8KB; 'loopback-wire.jsonl' = 512KB
            'control.jsonl' = 512KB; 'observer.jsonl' = 512KB; 'events.jsonl' = 512KB; 'sink.jsonl' = 512KB }
        if ($Phase -ceq 'baseline') {
            $allow['baseline-raw-input.json'] = 64KB
        }
        foreach ($name in $allow.Keys) {
            $relative = $prefix + $name
            if ($Mode -ceq 'Joined' -or (Test-Path -LiteralPath (Join-Path $run.FullName $relative) -PathType Leaf)) {
                $files[$name] = Read-Exact $relative $allow[$name]
            }
        }
    }
}
$encoded = [ordered]@{}
$sha = [Security.Cryptography.SHA256]::Create()
try {
    foreach ($name in $files.Keys) {
        $bytes = $files[$name]
        $encoded[$name] = @{
            base64 = [Convert]::ToBase64String($bytes)
            sha256 = [BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-', '').ToLowerInvariant()
        }
    }
} finally { $sha.Dispose() }
$record = @{ mode = $Mode; phase = $Phase; operatorNonce = $OperatorNonce; files = $encoded } |
    ConvertTo-Json -Depth 5 -Compress
[Console]::WriteLine('E3-PILOT-EVIDENCE ' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($record)))
