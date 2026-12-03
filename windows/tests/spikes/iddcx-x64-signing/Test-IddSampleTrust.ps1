Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'IddSample.Trust.ps1')

function Reset-Trial {
    $script:state = [pscustomobject]@{ thumbprint = 'A' * 40; trustedStores = @() }
    $script:fake = @{
        entries = @{}
        calls = [Collections.Generic.List[string]]::new()
        initialized = $false
        failImport = $null
        hideReadback = $null
        failPackage = $false
        recorded = @()
    }
    $script:acquired = [Collections.Generic.List[string]]::new()
    $script:root = "Cert:\LocalMachine\Root\$($state.thumbprint)"
    $script:publisher = "Cert:\LocalMachine\TrustedPublisher\$($state.thumbprint)"
}

function Test-Path {
    param([string]$LiteralPath)
    if (-not $fake.initialized) { throw 'The certificate provider was read before physical-store initialization.' }
    if ($fake.hideReadback -eq $LiteralPath -and $fake.entries.ContainsKey($LiteralPath)) {
        $fake.hideReadback = $null
        return $false
    }
    $fake.entries.ContainsKey($LiteralPath)
}

function Add-TrialStoreCertificate {
    param([string]$Store)

    if (-not $fake.initialized) { throw 'The store was not initialized before import.' }
    $fake.calls.Add("import $store")
    if ($store -eq $fake.failImport) { throw "Injected $store import failure." }
    $fake.entries["Cert:\LocalMachine\$store\$($state.thumbprint)"] = $true
}

function Initialize-TrialTrustStores {
    $fake.initialized = $true
}

function Remove-Item {
    [CmdletBinding()]
    param([string]$LiteralPath)
    $fake.calls.Add("remove $LiteralPath")
    $fake.entries.Remove($LiteralPath)
}

function Save-State { $fake.recorded = @($state.trustedStores) }
function Remove-TrialDevice { $fake.calls.Add('remove device') }
function Remove-TrialPackage {
    $fake.calls.Add('remove package')
    if ($fake.failPackage) { throw 'Injected package cleanup failure.' }
}

function Assert-True {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) { throw $Message }
}

Reset-Trial
$fake.entries[$publisher] = $true
$rejection = $null
try { Add-TrialTrust -AcquiredStores $acquired }
catch { $rejection = $_.Exception.Message }
finally { $cleanupErrors = @(Invoke-TrialCleanup -Stores $acquired) }
Assert-True ($rejection -match 'already exists.*TrustedPublisher') 'Expected a signer preflight rejection.'
Assert-True $fake.initialized 'Expected physical-store initialization before the first logical read.'
Assert-True ($acquired.Count -eq 0 -and $state.trustedStores.Count -eq 0) 'Preflight recorded unexpected ownership.'
Assert-True ((Test-Path -LiteralPath $publisher) -and -not (Test-Path -LiteralPath $root)) 'Preflight rollback changed existing trust.'
Assert-True (($fake.calls -join ',') -eq 'remove device,remove package') 'Preflight attempted a certificate mutation.'
Assert-True ($cleanupErrors.Count -eq 0) 'Preflight cleanup unexpectedly failed.'

Reset-Trial
$fake.failPackage = $true
Add-TrialTrust -AcquiredStores $acquired
$cleanupErrors = @(Invoke-TrialCleanup -Stores $acquired -KeepTrustForReinstall)
Assert-True ($cleanupErrors.Count -eq 1 -and $cleanupErrors[0] -match 'Remove trial package: Injected') 'Expected an actionable package error.'
Assert-True ($fake.entries.Count -eq 0 -and $state.trustedStores.Count -eq 0) 'Package failure skipped signer rollback.'

Reset-Trial
$fake.failImport = 'TrustedPublisher'
$rejection = $null
try { Add-TrialTrust -AcquiredStores $acquired }
catch { $rejection = $_.Exception.Message }
finally { $cleanupErrors = @(Invoke-TrialCleanup -Stores $acquired) }
Assert-True ($rejection -match 'Injected TrustedPublisher') 'Expected a failure during the second import.'
Assert-True (($acquired -join ',') -eq 'Root') 'The failed import was recorded as acquired.'
Assert-True ($fake.entries.Count -eq 0 -and $fake.recorded.Count -eq 0 -and $cleanupErrors.Count -eq 0) 'Rollback did not clear the first import.'
Assert-True ($fake.calls -inotcontains "remove $publisher") 'Rollback attempted to remove the failed import.'

Reset-Trial
$fake.hideReadback = $publisher
$rejection = $null
try { Add-TrialTrust -AcquiredStores $acquired }
catch { $rejection = $_.Exception.Message }
finally { $cleanupErrors = @(Invoke-TrialCleanup -Stores $acquired) }
Assert-True ($rejection -match 'could not be read back.*TrustedPublisher') 'Expected a failure to confirm the second import.'
Assert-True (($acquired -join ',') -eq 'Root,TrustedPublisher') 'Successful imports must be owned before readback.'
Assert-True ($fake.entries.Count -eq 0 -and $fake.recorded.Count -eq 0 -and $cleanupErrors.Count -eq 0) 'Rollback left a signer after readback failure.'

Reset-Trial
Add-TrialTrust -AcquiredStores $acquired
$cleanupErrors = @(Invoke-TrialCleanup -Stores $acquired -KeepPackageForExpiry)
Assert-True ($cleanupErrors.Count -eq 0 -and $fake.entries.Count -eq 2) 'Successful Secure Boot retention lost signer trust.'
Assert-True (($fake.recorded -join ',') -eq 'Root,TrustedPublisher') 'Successful Secure Boot did not record both acquired stores.'
Assert-True ($fake.calls -inotcontains 'remove package') 'Successful Secure Boot retention removed the package.'
$cleanupErrors = @(Invoke-TrialCleanup -Stores $acquired -KeepTrustForReinstall)
Assert-True ($cleanupErrors.Count -eq 0 -and $fake.entries.Count -eq 2) 'Expired load lost signer trust before reinstall.'
Assert-True ($fake.calls -icontains 'remove package') 'Expired load retained the staged package.'
$cleanupErrors = @(Invoke-TrialCleanup -Stores $acquired)
Assert-True ($cleanupErrors.Count -eq 0 -and $fake.entries.Count -eq 0) 'Expired reinstall cleanup kept signer trust.'

Write-Host 'IddCx signer preflight, rollback and expiry retention checks passed.'
