#Requires -Version 5.1
#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$RunDirectory,
    [Parameter(Mandatory)][ValidateSet('Ready', 'Status', 'Joined', 'Diagnostic')][string]$Mode,
    [Parameter(Mandatory)][ValidateSet('baseline', 'guarded-smoke')][string]$Phase,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{32}$')][string]$OperatorNonce
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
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

    public static string FinalPath(SafeFileHandle file) {
        FileInfo info;
        if (!GetFileInformationByHandle(file, out info)) throw new Win32Exception();
        if (info.Links != 1 || (info.Attributes & (0x10 | 0x400)) != 0)
            throw new InvalidOperationException("Expected a single-link regular pilot file.");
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

$files = [ordered]@{}
$prefix = 'console\E3Cursor\'
if ($Mode -ceq 'Ready') {
    $ready = Read-Exact ($prefix + 'loopback-ready.json') 8KB
    $receipt = Read-Json $ready
    $port, $count = if ($Phase -ceq 'baseline') { 54231, 1 } else { 54232, 2 }
    if ($receipt.operatorNonce -cne $OperatorNonce -or $receipt.identity.phase -cne $Phase -or
        $receipt.identity.trials -ne $count -or $receipt.port -ne $port -or
        $receipt.signature -cnotmatch '^[0-9a-f]{64}$') { throw 'Pilot readiness does not match the run pins.' }
    $files['loopback-ready.json'] = $ready
} else {
    $protectedReport = Read-Exact 'protected\result.json' 2MB
    $report = Read-Json $protectedReport
    $expectedMode = if ($Phase -ceq 'baseline') { 'cursor-repeat-baseline-1' } else { 'cursor-repeat-guarded-smoke-2' }
    if ($report.exercise -cne 'E3Cursor' -or $report.e3PilotMode -cne $expectedMode -or
        $report.e3PilotOperatorNonce -cne $OperatorNonce) { throw 'Protected report does not match the run pins.' }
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
