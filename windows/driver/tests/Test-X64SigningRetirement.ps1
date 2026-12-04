$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$runner = Join-Path $PSScriptRoot '..\Install-BackstageDisplayX64.ps1'
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($runner, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
foreach ($name in 'Complete-LocalInstall','Remove-PreviousInstall') {
    $definition = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name
    }, $false)
    . ([scriptblock]::Create($definition.Extent.Text))
}

$machine = Join-Path ([IO.Path]::GetTempPath()) ("backstage-retirement-" + [guid]::NewGuid().ToString('N'))
$previousId = '1' * 32
$previousDir = Join-Path $machine "driver-$previousId"
$null = New-Item -Path $previousDir -ItemType Directory -Force
$journal = Join-Path $machine 'current-signing.json'
$previousJournal = Join-Path $previousDir 'signing.json'
$certPath = Join-Path $previousDir 'signer.cer'
$trialTrustStores = @('Root','TrustedPublisher')
$subject = "CN=Backstage Display $previousId"
$rsa = [Security.Cryptography.RSA]::Create()
$leaf = $null
try {
    $request = [Security.Cryptography.X509Certificates.CertificateRequest]::new(
        $subject, $rsa, [Security.Cryptography.HashAlgorithmName]::SHA256,
        [Security.Cryptography.RSASignaturePadding]::Pkcs1)
    $leaf = $request.CreateSelfSigned([DateTimeOffset]::UtcNow.AddHours(-1), [DateTimeOffset]::UtcNow.AddHours(1))
    [IO.File]::WriteAllBytes($certPath, $leaf.RawData)
    $previous = [pscustomobject]@{
        operation = $previousId; subject = $subject; phase = 'installed'; publishedInf = 'oem1.inf'
        trustedStores = $trialTrustStores; thumbprint = $leaf.Thumbprint
        signerSha256 = (Get-FileHash -LiteralPath $certPath).Hash
    }
    $previous | ConvertTo-Json | Set-Content -LiteralPath $previousJournal
    $state = [pscustomobject]@{ phase = 'device'; priorOperation = $previousId; publishedInf = 'oem2.inf'; thumbprint = ('2' * 40) }
    $script:committed = 'oem1.inf'
    $script:failPackage = $false
    $script:failTrust = $false
    $script:packageRemovals = 0
    $script:trustRemovals = 0

    function Invoke-Bridge { return $script:committed }
    function Get-PlainItem([string]$Path) { Get-Item -LiteralPath $Path }
    function Assert-Pin([string]$Path, [string]$Hash) {
        if ((Get-FileHash -LiteralPath $Path).Hash -ne $Hash) { throw 'Pinned certificate changed.' }
    }
    function Save-State { $state | ConvertTo-Json | Set-Content -LiteralPath $journal }
    function Remove-OwnedPackage {
        if ($script:failPackage) { throw 'Injected package removal fault.' }
        $script:packageRemovals++
        $state.publishedInf = $null
        Save-State
    }
    function Clear-OwnedTrust {
        $script:trustRemovals++
        if ($script:failTrust) { throw 'Injected trust removal fault.' }
        $state.trustedStores = @()
        Save-State
    }
    function Expect-Error([string]$Message) {
        $errorText = $null
        try { Complete-LocalInstall }
        catch { $errorText = $_.Exception.Message }
        if ($errorText -notlike "*$Message*") { throw "Expected $Message and got $errorText." }
    }
    Expect-Error 'replacement driver is no longer'
    if ($script:packageRemovals -or $script:trustRemovals) { throw 'Failed binding modified previous resources.' }

    $script:committed = 'oem2.inf'
    $script:failPackage = $true
    Expect-Error 'Injected package removal'
    $failedPackage = Get-Content -LiteralPath $previousJournal -Raw | ConvertFrom-Json
    if ($failedPackage.phase -ne 'retiring' -or $failedPackage.publishedInf -ne 'oem1.inf' -or
        $script:trustRemovals) { throw 'A failed package removal must keep the previous signer trusted.' }
    $script:failPackage = $false
    $script:failTrust = $true
    Expect-Error 'Injected trust removal'
    $failed = Get-Content -LiteralPath $previousJournal -Raw | ConvertFrom-Json
    if ($failed.phase -ne 'retiring' -or $failed.publishedInf -or $failed.trustedStores.Count -ne 2 -or
        $state.phase -ne 'retirement') { throw 'Partial retirement was not retained for recovery.' }

    $script:failTrust = $false
    Complete-LocalInstall
    $done = Get-Content -LiteralPath $previousJournal -Raw | ConvertFrom-Json
    if ($done.phase -ne 'retired' -or $done.trustedStores.Count -or $state.phase -ne 'installed' -or
        $script:packageRemovals -ne 1 -or $script:trustRemovals -ne 2) { throw 'Retry did not complete exact retirement.' }
    Complete-LocalInstall
    if ($script:packageRemovals -ne 1 -or $script:trustRemovals -ne 2) { throw 'Retirement was repeated.' }
    Write-Host 'Retirement binding proof, interrupted package and trust removal, and retry passed.'
} finally {
    if ($leaf) { $leaf.Dispose() }
    $rsa.Dispose()
    Remove-Item -LiteralPath $machine -Recurse -Force
}
