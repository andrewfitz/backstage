$trialTrustStores = @('Root', 'TrustedPublisher')

function Get-ExistingTrialTrustStores {
    param([string[]]$Stores)

    foreach ($store in $Stores) {
        if (Test-Path -LiteralPath "Cert:\LocalMachine\$store\$($state.thumbprint)") { $store }
    }
}

function Add-TrialStoreCertificate {
    param([string]$Store)

    [BackstageE1.CertificateStore]::Add($Store, $certificate)
}

function Initialize-TrialTrustStores {
    foreach ($store in $trialTrustStores) {
        [BackstageE1.CertificateStore]::Initialize($store)
    }
}

function Add-TrialTrust {
    param([Collections.Generic.List[string]]$AcquiredStores)

    if ($state.trustedStores.Count) { throw 'The trial has recorded signer trust. Run Cleanup before starting another trial.' }
    # Initialize the normal physical stores before the certificate provider opens their logical views.
    Initialize-TrialTrustStores
    $existing = @(Get-ExistingTrialTrustStores -Stores $trialTrustStores)
    if ($existing.Count) {
        throw "The signer already exists in LocalMachine $($existing -join ', '). Prepare a fresh trial signer."
    }

    foreach ($store in $trialTrustStores) {
        if (Get-ExistingTrialTrustStores -Stores @($store)) {
            throw "The signer appeared in LocalMachine $store before import. Prepare a fresh trial signer."
        }
        Add-TrialStoreCertificate -Store $store
        $AcquiredStores.Add($store)
        $state.trustedStores += $store
        Save-State
        if (-not (Get-ExistingTrialTrustStores -Stores @($store))) {
            throw "The trial signer was added but could not be read back in LocalMachine $store."
        }
    }
}

function Remove-TrialTrust {
    param([string[]]$Stores)

    foreach ($store in $Stores) {
        try {
            $entry = "Cert:\LocalMachine\$store\$($state.thumbprint)"
            if (Test-Path -LiteralPath $entry) {
                Remove-Item -LiteralPath $entry -ErrorAction Stop
                if (Test-Path -LiteralPath $entry) { throw 'The certificate remains in the store.' }
            }
            $state.trustedStores = @($state.trustedStores | Where-Object { $_ -ne $store })
            Save-State
        } catch {
            "Remove signer $($state.thumbprint) from LocalMachine ${store}: $($_.Exception.Message)"
        }
    }
}

function Invoke-TrialCleanup {
    param([string[]]$Stores, [switch]$KeepPackageForExpiry, [switch]$KeepTrustForReinstall)

    $deviceAndPackageRemoved = $true
    try { Remove-TrialDevice }
    catch {
        $deviceAndPackageRemoved = $false
        "Remove trial device: $($_.Exception.Message)"
    }
    if (-not $KeepPackageForExpiry -or -not $deviceAndPackageRemoved) {
        try { Remove-TrialPackage }
        catch {
            $deviceAndPackageRemoved = $false
            "Remove trial package: $($_.Exception.Message)"
        }
    }
    if (-not ($KeepPackageForExpiry -or $KeepTrustForReinstall) -or -not $deviceAndPackageRemoved) {
        Remove-TrialTrust -Stores $Stores
    }
}
