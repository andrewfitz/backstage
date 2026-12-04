#Requires -Version 5.1
#Requires -RunAsAdministrator
[CmdletBinding()]
param([Parameter(Mandatory)][string]$GrantPath)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$grant = [IO.FileInfo]::new($GrantPath)
$programFiles = [Environment]::GetFolderPath('ProgramFiles')
if ($grant.Name -cnotmatch '^e3-pilot-(baseline|guarded-smoke|guarded)-[a-z0-9-]{1,48}\.json$' -or
    $grant.Directory.Parent.FullName -ine $programFiles) {
    throw 'Expected a fresh phase-specific grant in the pinned Program Files launcher directory.'
}
$trusted = @('S-1-5-18', 'S-1-5-32-544',
    'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
for ($directory = $grant.Directory; $directory; $directory = $directory.Parent) {
    if (!$directory.Exists -or ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'The grant directory is not regular.'
    }
    $security = $directory.GetAccessControl()
    if ($security.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trusted) {
        throw 'The grant directory is not protected.'
    }
    $unsafe = [Security.AccessControl.FileSystemRights]'Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership,WriteAttributes,WriteExtendedAttributes,CreateFiles'
    if ($directory.FullName -ieq $grant.Directory.FullName) {
        $unsafe = $unsafe -bor [Security.AccessControl.FileSystemRights]::CreateDirectories
    }
    foreach ($rule in $security.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq 'Allow' -and $rule.IdentityReference.Value -notin $trusted -and
            !($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
            ([int64]$rule.FileSystemRights -band ([int64]$unsafe -bor 0x50000000))) {
            throw 'The grant directory permits an untrusted writer.'
        }
    }
}
$line = [Console]::ReadLine()
if (!$line -or $line.Length -gt 256 -or $line -cnotmatch '^\{"loopbackKey":"[0-9a-f]{64}","operatorNonce":"[0-9a-f]{32}","rawMouseDeviceSha256":"[0-9a-f]{64}"\}$') {
    throw 'The private input must be one canonical pilot grant record.'
}
$data = $line | ConvertFrom-Json
if ($data.loopbackKey -ceq ('0' * 64) -or $data.operatorNonce -ceq ('0' * 32) -or
    $data.rawMouseDeviceSha256 -ceq ('0' * 64)) {
    throw 'The pilot grant cannot use an all-zero value.'
}
$acl = [Security.AccessControl.FileSecurity]::new()
$acl.SetOwner([Security.Principal.SecurityIdentifier]::new($trusted[1]))
$acl.SetAccessRuleProtection($true, $false)
foreach ($sid in $trusted[0], $trusted[1]) {
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        [Security.Principal.SecurityIdentifier]::new($sid), 'FullControl', 'Allow'))
}
$bytes = [Text.Encoding]::ASCII.GetBytes($line)
$file = [IO.FileStream]::new($grant.FullName, [IO.FileMode]::CreateNew, [Security.AccessControl.FileSystemRights]::Write,
    [IO.FileShare]::None, 4096, [IO.FileOptions]::None, $acl)
try { $file.Write($bytes, 0, $bytes.Length); $file.Flush($true) }
finally { $file.Dispose() }
[Console]::WriteLine('Protected E3 pilot grant staged.')
