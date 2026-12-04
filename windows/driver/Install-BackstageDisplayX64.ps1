#Requires -Version 5.1
#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Install','Resume','Rollback','Remove')][string]$Mode,
    [Parameter(Mandatory)][string]$MachineDirectory,
    [Parameter(Mandatory)][guid]$OperationId,
    [Parameter(Mandatory)][string]$Bridge,
    [Parameter(Mandatory)][ValidatePattern('^[a-fA-F0-9]{64}$')][string]$BridgeSha256,
    [string]$PackageDirectory,
    [string]$SignTool,
    [string]$Inf2Cat,
    [string]$InfSha256,
    [string]$DllSha256,
    [string]$SignToolSha256,
    [string]$Inf2CatSha256
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\scripts\WindowsTestContext.ps1')
if ($env:PROCESSOR_ARCHITECTURE -cne 'AMD64' -or -not [Environment]::Is64BitProcess -or
    (Get-NativeTestMachine) -ne 0x8664 -or [Environment]::OSVersion.Version.Build -lt 26100) {
    throw 'Expected native x64 Windows PowerShell on build 26100 or later.'
}
if (-not ('BackstageLocalDriverBoot' -as [type])) {
    Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;
public static class BackstageLocalDriverBoot {
    [DllImport("ntdll.dll")]
    private static extern int NtQuerySystemInformation(int kind, [In, Out] int[] data, int size, out int returned);
    public static bool TestSigningOff() {
        int returned;
        int[] data = new int[] { 8, 0 };
        return NtQuerySystemInformation(103, data, 8, out returned) == 0 && returned == 8 && (data[1] & 2) == 0;
    }
}
'@
}
if (-not (Confirm-SecureBootUEFI) -or -not [BackstageLocalDriverBoot]::TestSigningOff()) {
    throw 'This route requires Secure Boot on and TESTSIGN inactive.'
}

function Get-PlainItem([string]$Path) {
    $item = Get-Item -LiteralPath $Path
    $directory = if ($item -is [IO.DirectoryInfo]) { $item } else { $item.Directory }
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Redirected path: $Path." }
    for ($parent = $directory; $parent; $parent = $parent.Parent) {
        if ($parent.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Redirected parent of $Path." }
    }
    return $item
}

function Assert-ProtectedMachineDirectory([IO.DirectoryInfo]$Directory) {
    $parents = @([Environment]::GetFolderPath('ProgramFiles'), [Environment]::GetFolderPath('CommonApplicationData'))
    if (-not $Directory.Parent -or $Directory.Parent.FullName -notin $parents) {
        throw 'The machine state must be a direct child of native Program Files or ProgramData.'
    }
    $acl = Get-Acl -LiteralPath $Directory.FullName
    $descriptor = [Security.AccessControl.RawSecurityDescriptor]::new($acl.GetSecurityDescriptorBinaryForm(), 0)
    if (-not $descriptor.Owner -or $descriptor.Owner.Value -ne 'S-1-5-32-544' -or
        -not ([int]$descriptor.ControlFlags -band [int][Security.AccessControl.ControlFlags]::DiscretionaryAclProtected) -or
        -not $descriptor.DiscretionaryAcl) {
        throw 'Machine state requires Administrators ownership and a protected DACL.'
    }
    $expected = @{ 'S-1-5-18' = 0x1F01FF; 'S-1-5-32-544' = 0x1F01FF; 'S-1-5-32-545' = 0x1200A9 }
    $seen = @{}
    $inheritance = [int][Security.AccessControl.AceFlags]::ContainerInherit -bor [int][Security.AccessControl.AceFlags]::ObjectInherit
    foreach ($ace in $descriptor.DiscretionaryAcl) {
        if ($ace -isnot [Security.AccessControl.CommonAce] -or $ace.IsCallback -or
            $ace.AceQualifier -ne [Security.AccessControl.AceQualifier]::AccessAllowed -or [int]$ace.AceFlags -ne $inheritance) {
            throw 'Unexpected machine-state access rule.'
        }
        $sid = $ace.SecurityIdentifier.Value
        if (-not $expected.ContainsKey($sid) -or $seen.ContainsKey($sid) -or $ace.AccessMask -ne $expected[$sid]) {
            throw 'Unexpected machine-state access rule.'
        }
        $seen[$sid] = $true
    }
    if (-not $seen.ContainsKey('S-1-5-18') -or -not $seen.ContainsKey('S-1-5-32-544')) {
        throw 'Machine state requires inheritable full control for System and Administrators.'
    }
}

function Assert-Pin([string]$Path, [string]$Hash) {
    if ($Hash -notmatch '^[a-fA-F0-9]{64}$' -or (Get-FileHash -LiteralPath $Path).Hash -ine $Hash) {
        throw "SHA-256 mismatch or missing pin for $Path."
    }
}

function Get-SignerValidity([datetime]$UtcNow, [TimeZoneInfo]$Zone = [TimeZoneInfo]::Local) {
    if ($UtcNow.Kind -ne [DateTimeKind]::Utc) { throw 'Expected a UTC clock reading.' }
    $start = $UtcNow.AddTicks(-($UtcNow.Ticks % [TimeSpan]::TicksPerSecond))
    $end = $start.AddDays(1)
    $localStart = [TimeZoneInfo]::ConvertTimeFromUtc($start, $Zone)
    $localEnd = [TimeZoneInfo]::ConvertTimeFromUtc($end, $Zone)
    if ($Zone.IsAmbiguousTime($localStart) -or $Zone.IsAmbiguousTime($localEnd)) {
        throw 'The signing window endpoint falls in an ambiguous local clock hour.'
    }
    return @{ StartUtc = $start; EndUtc = $end; StartLocal = $localStart; EndLocal = $localEnd }
}

function Assert-ExactSignerValidity($Certificate, [hashtable]$Validity) {
    if ($Certificate.NotBefore.ToUniversalTime() -ne $Validity.StartUtc -or
        $Certificate.NotAfter.ToUniversalTime() -ne $Validity.EndUtc) {
        throw 'The exported signer does not have the exact requested 24-hour UTC validity interval.'
    }
}

function Invoke-Bridge([string]$Operation, [string[]]$Arguments) {
    $result = @(& $bridgePath $Operation $machine @Arguments)
    if ($LASTEXITCODE -ne 0) { throw "Driver setup $Operation failed with exit $LASTEXITCODE." }
    if ($Operation -in 'install','resume','remove' -and
        ($result.Count -ne 1 -or $result[0] -notin 'complete','reboot-required')) {
        throw "Driver setup $Operation did not return a valid completion status."
    }
    return ($result -join [Environment]::NewLine)
}

function Invoke-LocalTool([string]$Path, [string[]]$Arguments) {
    & $Path @Arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Verification or signing tool failed with exit $LASTEXITCODE." }
}

function Save-State {
    $temporary = "$journal.tmp"
    $state | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $temporary -Encoding UTF8
    if ([IO.File]::Exists($journal)) { [IO.File]::Replace($temporary, $journal, [NullString]::Value) }
    else { [IO.File]::Move($temporary, $journal) }
}

function Assert-StagedPackage {
    $storedInf = Invoke-Bridge 'store-inf' @($state.publishedInf)
    Assert-Pin $storedInf $state.infSha256
    $stored = Split-Path -Parent $storedInf
    Assert-Pin (Join-Path $stored 'BackstageDisplay.dll') $state.dllSha256
    Assert-Pin (Join-Path $stored 'BackstageDisplay.cat') $state.catSha256
}

function Assert-SignerStillTrusted {
    Assert-Pin $certificatePath $state.signerSha256
    $public = [Security.Cryptography.X509Certificates.X509Certificate2]::new($certificatePath)
    try {
        $now = [DateTime]::UtcNow
        if ($public.Thumbprint -ine $state.thumbprint -or $now -lt $public.NotBefore.ToUniversalTime() -or
            $now -gt $public.NotAfter.ToUniversalTime() -or $state.trustedStores.Count -ne $trialTrustStores.Count -or
            @(Get-ExistingTrialTrustStores -Stores $trialTrustStores).Count -ne $trialTrustStores.Count) {
            throw 'The operation signer is no longer valid and trusted.'
        }
    } finally { $public.Dispose() }
}

function Resolve-InterruptedStage {
    $matches = @(Get-WindowsDriver -Online | Where-Object {
        $_.OriginalFileName -and (Split-Path -Leaf $_.OriginalFileName) -ieq 'BackstageDisplay.inf' -and
        $_.Driver -match '^oem[0-9]+\.inf$'
    } | Where-Object {
        $storedCatalog = Join-Path (Split-Path -Parent $_.OriginalFileName) 'BackstageDisplay.cat'
        (Get-FileHash -LiteralPath $storedCatalog).Hash -ieq $state.catSha256
    })
    if ($matches.Count -gt 1) { throw 'Multiple staged packages match the operation catalog.' }
    if ($matches.Count -eq 1) {
        $state.publishedInf = $matches[0].Driver
        Assert-StagedPackage
        Save-State
    }
}

function Remove-OwnedPackage {
    $entry = Join-Path $env:SystemRoot "INF\$($state.publishedInf)"
    if (Test-Path -LiteralPath $entry) {
        Assert-StagedPackage
        Invoke-LocalTool (Join-Path $env:SystemRoot 'System32\pnputil.exe') @('/delete-driver',$state.publishedInf)
        if (Test-Path -LiteralPath $entry) { throw 'The exact OEM INF remains installed.' }
    }
    $state.publishedInf = $null
    Save-State
}

function Clear-OwnedTrust {
    $errors = @(Remove-TrialTrust -Stores $state.trustedStores)
    if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
}

function Complete-LocalInstall {
    if ($state.priorOperation) {
        $state.phase = 'retirement'
        Save-State
        if ((Invoke-Bridge 'current-started' @()) -ine $state.publishedInf) {
            throw 'The replacement driver is no longer the committed started package.'
        }
        Remove-PreviousInstall $state.priorOperation $state.thumbprint
    }
    $state.phase = 'installed'
    Save-State
}

function Remove-PreviousInstall([string]$PreviousId, [string]$CurrentThumbprint) {
    if ($PreviousId -notmatch '^[a-fA-F0-9]{32}$') { throw 'Invalid previous operation ID.' }
    $journal = Join-Path $machine "driver-$PreviousId\signing.json"
    $null = Get-PlainItem $journal
    $state = Get-Content -LiteralPath $journal -Raw | ConvertFrom-Json
    if ($state.operation -cne $PreviousId -or $state.subject -cne "CN=Backstage Display $PreviousId" -or
        $state.phase -notin 'installed','retiring','retired' -or
        $state.thumbprint -notmatch '^[a-fA-F0-9]{40}$' -or $state.thumbprint -ieq $CurrentThumbprint -or
        ($state.publishedInf -and $state.publishedInf -notmatch '^oem[0-9]+\.inf$') -or
        @($state.trustedStores | Where-Object { $_ -notin $trialTrustStores }).Count) {
        throw 'The previous signed package has an invalid ownership journal.'
    }
    if ($state.publishedInf -and $state.publishedInf -ieq (Invoke-Bridge 'current-started' @())) {
        throw 'The previous package is still the committed binding.'
    }
    if ($state.phase -eq 'retired') {
        if ($state.publishedInf -or $state.trustedStores.Count) { throw 'The retired journal still records owned resources.' }
        return
    }
    $certificatePath = Join-Path (Split-Path -Parent $journal) 'signer.cer'
    $null = Get-PlainItem $certificatePath
    Assert-Pin $certificatePath $state.signerSha256
    $public = [Security.Cryptography.X509Certificates.X509Certificate2]::new($certificatePath)
    try {
        if ($public.Thumbprint -ine $state.thumbprint -or $public.Subject -cne $state.subject) {
            throw 'The previous public signer differs from its journal.'
        }
    } finally { $public.Dispose() }
    $state.phase = 'retiring'
    Save-State
    if ($state.publishedInf) { Remove-OwnedPackage }
    Clear-OwnedTrust
    $state.phase = 'retired'
    Save-State
}

function Undo-LocalInstall {
    if ($state.phase -eq 'staging' -and -not $state.publishedInf) { Resolve-InterruptedStage }
    if ($state.publishedInf) {
        $null = Invoke-Bridge 'cancel' @($state.publishedInf)
        Remove-OwnedPackage
    }
    if ($state.thumbprint) {
        $keyPath = "Cert:\CurrentUser\My\$($state.thumbprint)"
        $personal = Get-Item -LiteralPath $keyPath -ErrorAction SilentlyContinue
        if ($personal) {
            if ($personal.Subject -cne $state.subject) { throw 'Unexpected signing certificate in the personal store.' }
            Remove-Item -LiteralPath $keyPath -DeleteKey
            if (Test-Path -LiteralPath $keyPath) { throw 'The signing certificate remains in the personal store.' }
        }
    } elseif (@(Get-ChildItem Cert:\CurrentUser\My | Where-Object Subject -CEQ $state.subject).Count) {
        throw 'Signer creation was interrupted before recording its thumbprint.'
    }
    Clear-OwnedTrust
    $state.phase = 'rolled-back'
    Save-State
}

$machineItem = Get-PlainItem $MachineDirectory
if ($machineItem -isnot [IO.DirectoryInfo]) { throw 'Expected an installer-owned protected machine directory.' }
Assert-ProtectedMachineDirectory $machineItem
$machine = $machineItem.FullName
$bridgePath = (Get-PlainItem $Bridge).FullName
Assert-Pin $bridgePath $BridgeSha256
Assert-BackstageTestImage $bridgePath 0x8664
$trustSource = Join-Path $PSScriptRoot '..\tests\spikes\iddcx-x64-signing'
. (Join-Path $trustSource 'IddSample.Trust.ps1')
if (-not ('BackstageE1.CertificateStore' -as [type])) { Add-Type -Path (Join-Path $trustSource 'IddSample.CertificateStore.cs') }
$lock = [IO.File]::Open((Join-Path $machine 'driver-local-signing.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
try {
    $id = $OperationId.ToString('N')
    $run = Join-Path $machine "driver-$id"
    $journal = Join-Path $run 'signing.json'
    $package = Join-Path $run 'package'
    $certificatePath = Join-Path $run 'signer.cer'
    $inf = Join-Path $package 'BackstageDisplay.inf'
    $dll = Join-Path $package 'BackstageDisplay.dll'
    $cat = Join-Path $package 'BackstageDisplay.cat'
    if ($Mode -ne 'Install') {
        $null = Get-PlainItem $run
        $null = Get-PlainItem $journal
        $state = Get-Content -LiteralPath $journal -Raw | ConvertFrom-Json
        if ($state.operation -cne $id -or $state.subject -cne "CN=Backstage Display $id" -or
            $state.bridgeSha256 -ine $BridgeSha256 -or
            ($state.thumbprint -and $state.thumbprint -notmatch '^[a-fA-F0-9]{40}$') -or
            ($state.publishedInf -and $state.publishedInf -notmatch '^oem[0-9]+\.inf$') -or
            @($state.trustedStores | Where-Object { $_ -notin $trialTrustStores }).Count) { throw 'Invalid signing journal.' }
        if (-not $state.PSObject.Properties['priorOperation']) {
            $state | Add-Member -NotePropertyName priorOperation -NotePropertyValue $null
        }
        if ($Mode -eq 'Rollback') {
            if ($state.phase -notin 'signing','staging','device','rolled-back') { throw 'No failed or pending install to roll back.' }
            Undo-LocalInstall
            return 'complete'
        }
        if ($Mode -eq 'Resume') {
            if ($state.phase -eq 'retirement') {
                Complete-LocalInstall
                return 'complete'
            }
            if ($state.phase -notin 'staging','device','device-reboot') { throw 'No exact device binding is pending.' }
            if (-not $state.publishedInf) { Resolve-InterruptedStage }
            if (-not $state.publishedInf) { throw 'No matching staged package. Use Rollback before starting another install.' }
            Assert-StagedPackage
            Assert-SignerStillTrusted
            $state.phase = 'device'
            Save-State
            $progress = Invoke-Bridge 'resume' @($state.publishedInf)
            if ($progress -eq 'complete') { Complete-LocalInstall }
            else { $state.phase = 'device-reboot'; Save-State }
            return $progress
        }
        if ($state.phase -notin 'installed','removing','removed') { throw 'No completed owned install to remove.' }
        if ($state.publishedInf) {
            $publishedPath = Join-Path $env:SystemRoot "INF\$($state.publishedInf)"
            if ($state.phase -eq 'installed' -or (Test-Path -LiteralPath $publishedPath)) { Assert-StagedPackage }
            $state.phase = 'removing'
            Save-State
            $progress = Invoke-Bridge 'remove' @($state.publishedInf)
            if ($progress -ne 'complete') { return $progress }
            Remove-OwnedPackage
        }
        Clear-OwnedTrust
        $state.phase = 'removed'
        Save-State
        return 'complete'
    }

    $committed = Invoke-Bridge 'current' @()
    if ($committed -notmatch '^(none|oem[0-9]+\.inf)$') { throw 'Unexpected committed package receipt.' }
    $previousId = $null
    foreach ($dir in Get-ChildItem -LiteralPath $machine -Filter 'driver-*' -Directory) {
        $existingJournal = Join-Path $dir.FullName 'signing.json'
        if (Test-Path -LiteralPath $existingJournal) {
            $null = Get-PlainItem $existingJournal
            $existing = Get-Content -LiteralPath $existingJournal -Raw | ConvertFrom-Json
            if ($existing.phase -in 'signing','staging','device','device-reboot','removing','retirement','retiring') {
                throw "Resolve the pending driver operation $($existing.operation) before starting an install."
            }
            if ($existing.phase -eq 'installed') {
                if ($previousId -or $existing.publishedInf -ine $committed -or $committed -eq 'none' -or
                    $existing.operation -notmatch '^[a-fA-F0-9]{32}$' -or $dir.Name -cne "driver-$($existing.operation)") {
                    throw 'The committed driver has ambiguous local signing ownership.'
                }
                $previousId = $existing.operation
            }
        }
    }
    if ($committed -ne 'none' -and -not $previousId) { throw 'The committed driver has no owned signing journal.' }
    $signToolPath = (Get-PlainItem $SignTool).FullName
    $inf2CatPath = (Get-PlainItem $Inf2Cat).FullName
    Assert-Pin $signToolPath $SignToolSha256
    Assert-Pin $inf2CatPath $Inf2CatSha256
    $source = (Get-PlainItem $PackageDirectory).FullName
    $null = New-Item -Path $run -ItemType Directory
    $null = New-Item -Path $package -ItemType Directory
    Copy-Item -LiteralPath (Join-Path $source 'BackstageDisplay.inf'), (Join-Path $source 'BackstageDisplay.dll') -Destination $package
    Assert-Pin $inf $InfSha256
    Assert-Pin $dll $DllSha256
    Assert-BackstageTestImage $dll 0x8664 -Dll
    if ((Get-AuthenticodeSignature -LiteralPath $dll).Status -ne 'NotSigned') { throw 'Expected an unsigned build artifact.' }
    $state = [pscustomobject]@{
        operation = $id; phase = 'signing'; bridgeSha256 = $BridgeSha256
        subject = "CN=Backstage Display $id"; thumbprint = $null; trustedStores = @()
        publishedInf = $null; infSha256 = $InfSha256; dllSha256 = $null; catSha256 = $null; signerSha256 = $null
        priorOperation = $previousId
        signerNotBeforeUtc = $null; signerNotAfterUtc = $null
    }
    Save-State
    if (@(Get-ChildItem Cert:\CurrentUser\My | Where-Object Subject -CEQ $state.subject).Count) {
        throw 'The per-operation signer subject is already present.'
    }
    $key = $null
    $certificate = $null
    $deviceCommitted = $false
    try {
        try {
            $validity = Get-SignerValidity ([DateTime]::UtcNow)
            $keyOptions = @{
                Type = 'CodeSigningCert'; Subject = $state.subject; CertStoreLocation = 'Cert:\CurrentUser\My'
                KeyExportPolicy = 'NonExportable'; KeyAlgorithm = 'RSA'; HashAlgorithm = 'SHA256'
                NotBefore = $validity.StartLocal; NotAfter = $validity.EndLocal
            }
            $key = New-SelfSignedCertificate @keyOptions
            $state.thumbprint = $key.Thumbprint
            Save-State
            Export-Certificate -Cert $key -FilePath $certificatePath | Out-Null
            $certificate = [Security.Cryptography.X509Certificates.X509Certificate2]::new($certificatePath)
            if ($certificate.Thumbprint -ine $state.thumbprint -or $certificate.Subject -cne $state.subject -or
                $certificate.HasPrivateKey) { throw 'The exported public signer differs from the created signing certificate.' }
            Assert-ExactSignerValidity $certificate $validity
            $state.signerNotBeforeUtc = $certificate.NotBefore.ToUniversalTime().ToString('o')
            $state.signerNotAfterUtc = $certificate.NotAfter.ToUniversalTime().ToString('o')
            Save-State
            Invoke-LocalTool $signToolPath @('sign','/fd','SHA256','/sha1',$state.thumbprint,$dll)
            Invoke-LocalTool $inf2CatPath @("/driver:$package",'/os:10_GE_X64','/uselocaltime')
            Invoke-LocalTool $signToolPath @('sign','/fd','SHA256','/sha1',$state.thumbprint,$cat)
        } finally {
            if ($key) {
                $entry = "Cert:\CurrentUser\My\$($key.Thumbprint)"
                Remove-Item -LiteralPath $entry -DeleteKey
                if (Test-Path -LiteralPath $entry) { throw 'The signing certificate remains in the personal store.' }
            }
        }
        $state.signerSha256 = (Get-FileHash -LiteralPath $certificatePath).Hash
        $state.dllSha256 = (Get-FileHash -LiteralPath $dll).Hash
        $state.catSha256 = (Get-FileHash -LiteralPath $cat).Hash
        Save-State
        Add-TrialTrust -AcquiredStores ([Collections.Generic.List[string]]::new())
        $verify = @{
            PackageDirectory = $package; SignToolPath = $signToolPath; InfSha256 = $state.infSha256
            DllSha256 = $state.dllSha256; CatalogSha256 = $state.catSha256
            SignToolSha256 = $SignToolSha256; SignerSha256 = $state.signerSha256
        }
        & (Join-Path $PSScriptRoot 'Test-BackstageDisplayX64Package.ps1') @verify |
            ConvertTo-Json | Set-Content -LiteralPath (Join-Path $run 'verification.json') -Encoding UTF8
        $state.phase = 'staging'
        Save-State
        $published = Invoke-Bridge 'stage' @($inf)
        if ($published -notmatch '^oem[0-9]+\.inf$') { throw 'Invalid or missing OEM INF receipt.' }
        $state.publishedInf = $published
        Save-State
        Assert-StagedPackage
        $state.phase = 'device'
        Save-State
        $progress = Invoke-Bridge 'install' @($published)
        $deviceCommitted = $progress -eq 'complete'
        if ($deviceCommitted) { Complete-LocalInstall }
        else { $state.phase = 'device-reboot'; Save-State }
        return $progress
    } catch {
        $failure = $_
        if ($deviceCommitted) { throw $failure }
        try { Undo-LocalInstall }
        catch { throw "$($failure.ToString()) Rollback: $($_.ToString())" }
        throw $failure
    } finally {
        if ($certificate) { $certificate.Dispose() }
        if ($key) { $key.Dispose() }
    }
} finally { $lock.Dispose() }
