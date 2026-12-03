#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('PrimaryRefusal', 'LeasedLifecycle')][string]$Mode,
    [Parameter(Mandatory)][ValidatePattern('^[a-z0-9][a-z0-9_-]{0,14}$')][string]$Computer,
    [Parameter(Mandatory)][guid]$MachineGuid,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{12}$')][string]$Mac,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$ManifestSha256,
    [Parameter(Mandatory)][string]$ResultDirectory,
    [int[]]$ExpectedLeaseBounds
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$stage = [IO.DirectoryInfo]::new($PSScriptRoot)
if ($stage.Parent.FullName -ine [Environment]::GetFolderPath('ProgramFiles') -or
    $stage.Name -cnotmatch '^Backstage-WS5-[A-Za-z0-9_-]{1,40}$') { throw 'Use a protected WS5 stage under Program Files.' }
$trusted = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
function Assert-Protected($Object) {
    if (!$Object.Exists -or $Object.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Missing or redirected WS5 asset.' }
    $acl = $Object.GetAccessControl()
    if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trusted) { throw 'Untrusted WS5 asset owner.' }
    $unsafe = [Security.AccessControl.FileSystemRights]'Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership,Write'
    foreach ($ace in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($ace.AccessControlType -eq 'Allow' -and $ace.IdentityReference.Value -notin $trusted -and
            !($ace.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
            ([int64]$ace.FileSystemRights -band ([int64]$unsafe -bor 0x50000000))) { throw 'Untrusted WS5 asset writer.' }
    }
}
foreach ($name in '.', 'bin', 'bin\deps', 'bin\examples') {
    Assert-Protected ([IO.DirectoryInfo]::new((Join-Path $stage.FullName $name)))
}
$manifest = Join-Path $stage.FullName 'SHA256SUMS'
Assert-Protected ([IO.FileInfo]::new($manifest))
if ((Get-FileHash -LiteralPath $manifest).Hash -ine $ManifestSha256) { throw 'WS5 manifest differs from the host pin.' }
$expected = @('Invoke-Ws5Fixture.ps1', 'IddSample.Native.cs', 'bin/backstage-display-probe.exe',
    'bin/deps/native_fixture.exe', 'bin/examples/fixture.exe', 'bin/examples/backstage_fixture_hook.dll')
$seen = @{}
foreach ($line in (Get-Content -LiteralPath $manifest)) {
    if ($line -cnotmatch '^([0-9a-f]{64})  ([-A-Za-z0-9_./]+)$') { throw 'Malformed WS5 manifest.' }
    $hash, $name = $Matches[1], $Matches[2]
    if ($name -cnotin $expected -or $seen.ContainsKey($name)) { throw 'Unexpected WS5 manifest member.' }
    $path = Join-Path $stage.FullName ($name.Replace('/', '\'))
    Assert-Protected ([IO.FileInfo]::new($path))
    if ((Get-FileHash -LiteralPath $path).Hash -ine $hash) { throw 'WS5 asset differs from the host pin.' }
    $seen[$name] = $true
}
if ($seen.Count -ne $expected.Count) { throw 'WS5 manifest is incomplete.' }
Add-Type -AssemblyName WindowsBase, PresentationCore, System.Xaml
$nativeReferences = @('System.dll', 'System.Drawing.dll', 'System.Windows.Forms.dll',
    [System.Windows.Int32Rect].Assembly.Location, [System.Windows.Media.Imaging.WmpBitmapDecoder].Assembly.Location,
    [System.Xaml.XamlReader].Assembly.Location)
Add-Type -Path (Join-Path $stage.FullName 'IddSample.Native.cs') -ReferencedAssemblies $nativeReferences
$whoami = Join-Path ([Environment]::SystemDirectory) 'whoami.exe'
$groups = @(& $whoami /groups /fo csv /nh)
if ($LASTEXITCODE -ne 0 -or @($groups | Where-Object { $_ -match '"S-1-16-8192"' }).Count -ne 1 -or
    ![BackstageE0.Native]::IsNativeArm64() -or
    [Diagnostics.Process]::GetCurrentProcess().SessionId -ne [BackstageE0.Native]::WTSGetActiveConsoleSessionId() -or
    [BackstageE0.Native]::InputDesktopName() -cne 'Default') { throw 'Expected the unlocked native ARM64 medium console.' }
$result = [IO.DirectoryInfo]::new($ResultDirectory)
if ($result.Exists -or !$result.Parent.Exists -or $result.Parent.Attributes -band [IO.FileAttributes]::ReparsePoint) {
    throw 'Expected a fresh result directory under the approved parent.'
}
[void]$result.Create()
$probe = Join-Path $stage.FullName 'bin\backstage-display-probe.exe'
function Read-Topology {
    $rows = @(& $probe 'console-topology' $Computer ($MachineGuid.ToString('D')) $Mac)
    if ($LASTEXITCODE -ne 0 -or $rows.Count -ne 1) { throw 'Pinned native console topology read failed.' }
    $record = $rows[0] | ConvertFrom-Json
    if ($record.event -cne 'console-topology') { throw 'Unexpected native topology evidence.' }
    return $record.data
}
$before = Read-Topology
$ownedInstance = 'ROOT\BACKSTAGEDISPLAY\0000'
$owned = @($before.active.paths | Where-Object { $_.adapter_instance -ieq $ownedInstance })
$original = @($before.active.paths | Where-Object { $_.adapter_instance -ine $ownedInstance })
if ($original.Count -ne 1 -or $original[0].bounds.x -ne 0 -or $original[0].bounds.y -ne 0 -or
    $original[0].bounds.width -ne 1024 -or $original[0].bounds.height -ne 768) {
    throw 'Expected the independently pinned recovery clone original display.'
}
$test = 'cooperative_refuses_primary_only'
if ($Mode -eq 'PrimaryRefusal') {
    if ($owned.Count -or ($null -ne $ExpectedLeaseBounds -and $ExpectedLeaseBounds.Length -ne 0)) {
        throw 'Primary-only prerequisite expects no leased display.'
    }
} else {
    if ($owned.Count -ne 1 -or $null -eq $ExpectedLeaseBounds -or $ExpectedLeaseBounds.Length -ne 4) {
        throw 'One already-owned protected lease is required.'
    }
    $bounds = $owned[0].bounds
    if ($bounds.x -ne $ExpectedLeaseBounds[0] -or $bounds.y -ne $ExpectedLeaseBounds[1] -or
        $bounds.width -ne $ExpectedLeaseBounds[2] -or $bounds.height -ne $ExpectedLeaseBounds[3] -or
        !$owned[0].monitor_path -or $owned[0].monitor_path -ieq $original[0].monitor_path) {
        throw 'Leased output differs from the independently pinned test monitor.'
    }
    $test = 'cooperative_startup'
}
$before | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath (Join-Path $result.FullName 'before.json') -Encoding UTF8
$launch = @{
    FilePath = Join-Path $stage.FullName 'bin\deps\native_fixture.exe'
    WorkingDirectory = $stage.FullName
    ArgumentList = @('--ignored', '--exact', $test, '--nocapture')
    NoNewWindow = $true; PassThru = $true; Wait = $true
    RedirectStandardOutput = Join-Path $result.FullName 'stdout.txt'
    RedirectStandardError = Join-Path $result.FullName 'stderr.txt'
}
$child = Start-Process @launch
try { $code = $child.ExitCode } finally { $child.Dispose() }
$after = Read-Topology
$same = ($after | ConvertTo-Json -Depth 20 -Compress) -ceq ($before | ConvertTo-Json -Depth 20 -Compress)
$after | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath (Join-Path $result.FullName 'after.json') -Encoding UTF8
$trace = Get-Content -LiteralPath (Join-Path $result.FullName 'stdout.txt') -Raw
$ok = $code -eq 0 -and $trace -match 'test result: ok\. 1 passed; 0 failed;' -and $same
[ordered]@{ ok = $ok; mode = $Mode; test = $test; exit = $code; topologyUnchanged = $same
    manifestSha256 = $ManifestSha256; tested = 'cooperative ARM64 fixture only' } |
    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $result.FullName 'result.pending') -Encoding UTF8
[IO.File]::Move((Join-Path $result.FullName 'result.pending'), (Join-Path $result.FullName 'result.json'))
if (!$ok) { exit 1 }
