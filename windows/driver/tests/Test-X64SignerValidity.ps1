$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$runner = Join-Path $PSScriptRoot '..\Install-BackstageDisplayX64.ps1'
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($runner, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
foreach ($name in 'Get-SignerValidity','Assert-ExactSignerValidity') {
    $definition = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name
    }, $false)
    . ([scriptblock]::Create($definition.Extent.Text))
}

$pacific = [TimeZoneInfo]::FindSystemTimeZoneById('Pacific Standard Time')
$beforeSpring = [DateTimeOffset]::Parse('2026-03-07T12:00:00.9434321Z').UtcDateTime
$window = Get-SignerValidity $beforeSpring $pacific
if ($window.StartUtc -ne [DateTimeOffset]::Parse('2026-03-07T12:00:00Z').UtcDateTime -or
    $window.EndUtc - $window.StartUtc -ne [TimeSpan]::FromDays(1) -or
    $window.EndLocal - $window.StartLocal -ne [TimeSpan]::FromHours(25)) {
    throw 'The requested validity should be a whole-second 24 UTC hours through the DST transition.'
}
$ambiguous = [DateTimeOffset]::Parse('2026-11-01T08:30:00Z').UtcDateTime
$rejection = $null
try { $null = Get-SignerValidity $ambiguous $pacific } catch { $rejection = $_.Exception.Message }
if ($rejection -notlike '*ambiguous local clock hour*') { throw 'An ambiguous boundary was accepted.' }
$rejection = $null
try { $null = Get-SignerValidity ($ambiguous.AddDays(-1)) $pacific } catch { $rejection = $_.Exception.Message }
if ($rejection -notlike '*ambiguous local clock hour*') { throw 'An ambiguous end boundary was accepted.' }

$rsa = [Security.Cryptography.RSA]::Create()
try {
    $request = [Security.Cryptography.X509Certificates.CertificateRequest]::new(
        'CN=Validity fixture', $rsa, [Security.Cryptography.HashAlgorithmName]::SHA256,
        [Security.Cryptography.RSASignaturePadding]::Pkcs1)
    $certificate = $request.CreateSelfSigned([DateTimeOffset]$window.StartUtc, [DateTimeOffset]$window.EndUtc)
    $public = [Security.Cryptography.X509Certificates.X509Certificate2]::new($certificate.RawData)
    try { Assert-ExactSignerValidity $public $window }
    finally { $public.Dispose(); $certificate.Dispose() }
    $certificate = $request.CreateSelfSigned(
        [DateTimeOffset]$window.StartUtc.AddMinutes(-10), [DateTimeOffset]$window.EndUtc.AddHours(8))
    $public = [Security.Cryptography.X509Certificates.X509Certificate2]::new($certificate.RawData)
    $rejection = $null
    try { Assert-ExactSignerValidity $public $window } catch { $rejection = $_.Exception.Message }
    finally { $public.Dispose(); $certificate.Dispose() }
    if ($rejection -notlike '*exact requested 24-hour*') { throw 'An overlong DER validity was accepted.' }
} finally { $rsa.Dispose() }
Write-Host 'Whole-second UTC validity, DST boundaries, exact DER acceptance and overlong DER rejection passed.'
