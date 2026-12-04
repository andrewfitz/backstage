#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageDirectory,
    [Parameter(Mandatory)][string]$SignToolPath,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$InfSha256,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$DllSha256,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$CatalogSha256,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$SignToolSha256,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$SignerSha256
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'Package trust verification requires Windows.' }
. (Join-Path $PSScriptRoot '..\scripts\WindowsTestContext.ps1')
$machine = (Get-BackstageTestTarget 'x64').Machine
if ($env:PROCESSOR_ARCHITECTURE -cne 'AMD64' -or -not [Environment]::Is64BitProcess -or
    (Get-NativeTestMachine) -ne $machine -or [Environment]::OSVersion.Version.Build -lt 26100) {
    throw 'Run from native x64 PowerShell on Windows build 26100 or later.'
}

$package = Get-Item -LiteralPath $PackageDirectory
$signTool = Get-Item -LiteralPath $SignToolPath
if ($package -isnot [IO.DirectoryInfo] -or $package.Attributes -band [IO.FileAttributes]::ReparsePoint) {
    throw 'Expected a regular package directory.'
}
if ($signTool -isnot [IO.FileInfo] -or $signTool.Name -ine 'signtool.exe') {
    throw 'Supply the exact EWDK signtool.exe path.'
}
$inf = Join-Path $package.FullName 'BackstageDisplay.inf'
$dll = Join-Path $package.FullName 'BackstageDisplay.dll'
$catalog = Join-Path $package.FullName 'BackstageDisplay.cat'
$pins = [ordered]@{
    $inf = $InfSha256
    $dll = $DllSha256
    $catalog = $CatalogSha256
    $signTool.FullName = $SignToolSha256
}

function Get-CertificateSha256 {
    param($Certificate)

    $sha256 = [Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($sha256.ComputeHash($Certificate.RawData)).Replace('-', '') }
    finally { $sha256.Dispose() }
}

function Assert-TrustedSignature {
    param([string]$Path)

    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($signature.Status -ne 'Valid' -or -not $signature.SignerCertificate -or
        $signature.SignatureType -ne 'Authenticode') {
        throw "Expected a valid embedded Authenticode signature on $Path."
    }
    $certificate = $signature.SignerCertificate
    if ((Get-CertificateSha256 $certificate) -ine $SignerSha256) { throw "Unexpected signer on $Path." }
    $now = [DateTime]::UtcNow
    if ($now -lt $certificate.NotBefore.ToUniversalTime() -or $now -gt $certificate.NotAfter.ToUniversalTime()) {
        throw "Signer is outside its validity interval on $Path."
    }
    return $certificate
}

function Assert-CatalogMember {
    param([string]$Path)

    $verification = @(& $signTool.FullName verify /pa /c $catalog $Path)
    if ($LASTEXITCODE -ne 0) { throw "SignTool could not verify $Path against the pinned catalog. $($verification -join ' ')" }
}

$opened = [Collections.Generic.List[IO.FileStream]]::new()
try {
    # Hold each exact input through verification so a concurrent writer cannot replace it.
    foreach ($entry in $pins.GetEnumerator()) {
        $item = Get-Item -LiteralPath $entry.Key
        if ($item -isnot [IO.FileInfo] -or $item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Expected a regular file at $($entry.Key)."
        }
        $stream = [IO.File]::Open($item.FullName, 'Open', 'Read', 'Read')
        $opened.Add($stream)
        if ((Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ine $entry.Value) {
            throw "SHA-256 mismatch for $($item.Name)."
        }
    }
    Assert-BackstageTestImage -Path $dll -Machine $machine -Dll
    Assert-BackstageTestImage -Path $signTool.FullName -Machine $machine
    $infText = Get-Content -LiteralPath $inf -Raw
    $amd64Models = [regex]::Match($infText, '(?im)^\[Backstage\.NTamd64\.10\.0\.\.\.26100\][ \t]*\r?\n(?<models>[^\[]*)')
    if ($infText -notmatch '(?im)^\s*CatalogFile\s*=\s*BackstageDisplay\.cat\s*$' -or
        $amd64Models.Groups['models'].Value -notmatch '(?im)^\s*%DeviceName%\s*=\s*Backstage_Install\s*,\s*Root\\BackstageDisplay\s*$') {
        throw 'The pinned INF does not identify the Backstage Display package.'
    }
    $signer = Assert-TrustedSignature $dll
    $null = Assert-TrustedSignature $catalog
    foreach ($store in 'Root', 'TrustedPublisher') {
        $entry = Get-Item -LiteralPath "Cert:\LocalMachine\$store\$($signer.Thumbprint)" -ErrorAction SilentlyContinue
        if (-not $entry -or (Get-CertificateSha256 $entry) -ine $SignerSha256) {
            throw "Expected the exact public signer in LocalMachine $store."
        }
    }
    Assert-CatalogMember $inf
    Assert-CatalogMember $dll

    [pscustomobject]@{
        package = 'BackstageDisplay'
        architecture = 'x64'
        verification = 'valid-signer-and-catalog-membership'
        infSha256 = $InfSha256.ToUpperInvariant()
        dllSha256 = $DllSha256.ToUpperInvariant()
        catalogSha256 = $CatalogSha256.ToUpperInvariant()
        signerSha256 = $SignerSha256.ToUpperInvariant()
        signerNotAfterUtc = $signer.NotAfter.ToUniversalTime().ToString('o')
        signToolSha256 = $SignToolSha256.ToUpperInvariant()
    }
} finally {
    foreach ($stream in $opened) { $stream.Dispose() }
}
