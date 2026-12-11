#Requires -Version 5.1
#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Prepare', 'Control', 'SecureBoot', 'ExpiredLoad', 'ExpiredReinstall', 'Cleanup')]
    [string]$Mode,
    [Parameter(Mandatory)][string]$TrialDirectory,
    [Parameter(Mandatory)][string]$ExpectedComputerName,
    [Parameter(Mandatory)][guid]$ExpectedMachineGuid,
    [Parameter(Mandatory)][ValidatePattern('^(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}$')]
    [string]$ExpectedMacAddress,
    [string]$PackageDirectory,
    [string]$KitRoot,
    [datetime]$CertificateExpiry,
    [ValidateSet('Software', 'Root')][string]$Enumeration,
    [ValidateRange(5, 120)][int]$FrameWaitSeconds = 15,
    [switch]$RetainForExpiry,
    [switch]$RequireMemoryIntegrity
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$sampleProbeDirectory = Join-Path $PSScriptRoot '..\iddcx-sample'
. (Join-Path $sampleProbeDirectory 'IddSample.Device.ps1')
. (Join-Path $sampleProbeDirectory 'IddSample.Frames.ps1')
. (Join-Path $PSScriptRoot 'IddSample.Trust.ps1')

$expectedMac = $ExpectedMacAddress -replace '[:-]'
$computer = Get-CimInstance -ClassName Win32_ComputerSystem
$os = Get-CimInstance -ClassName Win32_OperatingSystem
$mac = @(Get-CimInstance -ClassName Win32_NetworkAdapter | Where-Object {
    $_.MACAddress -and ($_.MACAddress -replace '[:-]') -eq $expectedMac
})
$knownModel = $computer.Model -match 'QEMU|UTM|Virtual Machine' -or
    ($computer.Manufacturer -ceq 'QEMU' -and $computer.Model -ceq 'Standard PC (Q35 + ICH9, 2009)')
if ($env:COMPUTERNAME -ne $ExpectedComputerName -or $mac.Count -ne 1 -or
    [guid](Get-ItemPropertyValue -Path 'HKLM:\SOFTWARE\Microsoft\Cryptography' -Name MachineGuid) -ne $ExpectedMachineGuid -or
    $computer.Manufacturer -notmatch 'QEMU|UTM|Apple' -or -not $knownModel -or
    $os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 26100) {
    throw 'The host does not match the intended disposable QEMU/UTM Windows 11 guest.'
}

$nativeSource = Join-Path $sampleProbeDirectory 'IddSample.Native.cs'
Add-Type -AssemblyName WindowsBase, PresentationCore, System.Xaml
$nativeReferences = @('System.dll', 'System.Drawing.dll', 'System.Windows.Forms.dll',
    [System.Windows.Int32Rect].Assembly.Location, [System.Windows.Media.Imaging.WmpBitmapDecoder].Assembly.Location,
    [System.Xaml.XamlReader].Assembly.Location)
Add-Type -Path $nativeSource -ReferencedAssemblies $nativeReferences
if (-not [BackstageE0.Native]::IsNativeX64()) { throw 'Expected native x64 Windows and native x64 PowerShell.' }

$secureBoot = Confirm-SecureBootUEFI
$integrity = [BackstageE0.Native]::CodeIntegrityOptions()
$testSigning = ($integrity -band 2) -ne 0
$memoryIntegrity = ($integrity -band 0x400) -ne 0
if ($Mode -eq 'Control' -and ($secureBoot -or -not $testSigning)) {
    throw 'The control needs Secure Boot off and TESTSIGN active.'
}
if ($Mode -in 'SecureBoot', 'ExpiredLoad', 'ExpiredReinstall' -and (-not $secureBoot -or $testSigning)) {
    throw 'This trial needs Secure Boot on and TESTSIGN inactive.'
}
if ($RequireMemoryIntegrity -and -not $memoryIntegrity) {
    throw 'The running boot does not have HVCI kernel-mode enforcement.'
}
if ($RetainForExpiry -and $Mode -ne 'SecureBoot') {
    throw 'Only a successful Secure Boot trial can retain its package for expiry.'
}

$driverName = 'IddSampleDriver'
$driverFiles = 'IddSampleDriver.inf', 'IddSampleDriver.dll', 'IddSampleDriver.cat'
$revision = '39e0588ea6fed6b58ae127f3ffed33c9ef7d0b98'
$trial = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($TrialDirectory)
$statePath = Join-Path $trial 'trial.json'
$packagePath = Join-Path $trial 'package'
$certificatePath = Join-Path $trial 'x64-sample.cer'
$graphicsKey = 'HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers'
$captureKey = Join-Path $graphicsKey 'IddCxFrameCapture'

function Save-State {
    $temporary = "$statePath.tmp"
    $state | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $temporary -Encoding UTF8
    if ([IO.File]::Exists($statePath)) { [IO.File]::Replace($temporary, $statePath, [NullString]::Value) }
    else { [IO.File]::Move($temporary, $statePath) }
}

function Initialize-TrialEnumeration {
    param($TrialState, [string]$Requested)

    # Trials prepared before root enumeration always used a software device.
    if (-not $TrialState.PSObject.Properties['enumeration']) {
        $TrialState | Add-Member -NotePropertyName enumeration -NotePropertyValue 'Software'
    }
    if ($TrialState.enumeration -notin 'Software', 'Root') { throw 'The trial records an invalid enumeration method.' }
    if ($Requested -and $Requested -ne $TrialState.enumeration) {
        throw "This trial was prepared for $($TrialState.enumeration) enumeration. Use the recorded method or prepare a fresh trial."
    }
}

function Staged-Samples {
    Get-WindowsDriver -Online | Where-Object {
        $_.OriginalFileName -and (Split-Path $_.OriginalFileName -Leaf) -ieq 'IddSampleDriver.inf'
    }
}

function Assert-StagedOwnership {
    if ($state.publishedInf -notmatch '^oem\d+\.inf$') { throw 'The trial has no recorded published INF.' }
    $installed = Join-Path $env:windir "INF\$($state.publishedInf)"
    if (-not (Test-Path -LiteralPath $installed) -or (Get-FileHash -LiteralPath $installed).Hash -ne $state.infSha256) {
        throw "The recorded OEM INF is missing or has different contents: $($state.publishedInf)."
    }
    $entry = @(Staged-Samples | Where-Object Driver -eq $state.publishedInf)
    if ($entry.Count -ne 1) { throw 'The recorded INF is not a unique staged sample.' }
    $installedCatalog = Join-Path (Split-Path $entry[0].OriginalFileName) "$driverName.cat"
    if ((Get-FileHash -LiteralPath $installedCatalog).Hash -ne $state.catSha256) {
        throw 'The installed catalog differs from the trial catalog.'
    }
}

function Remove-TrialPackage {
    if (-not $state.publishedInf) { return }
    $installed = Join-Path $env:windir "INF\$($state.publishedInf)"
    if (Test-Path -LiteralPath $installed) {
        Assert-StagedOwnership
        & "$env:windir\System32\pnputil.exe" /delete-driver $state.publishedInf | Out-Host
        if ($LASTEXITCODE -ne 0 -or (Test-Path -LiteralPath $installed)) {
            throw "Could not remove the exact trial package: $($state.publishedInf)."
        }
    }
    $state.publishedInf = $null
    Save-State
}

function Remove-TrialDevice {
    if (-not $state.deviceInstance) { return }
    if ($state.enumeration -eq 'Root') {
        Remove-RootSamplePnpInstance -InstanceId $state.deviceInstance
    } else {
        Remove-SamplePnpInstance -InstanceId $state.deviceInstance
    }
    $state.deviceInstance = $null
    Save-State
}

function Test-Frames($instance, [string]$captureDirectory) {
    $deadline = [DateTime]::UtcNow.AddSeconds(60)
    do {
        $targets = @([BackstageE0.Native]::ActiveTargets())
        $target = Get-ExtendedSampleTarget -InstanceId $instance -Targets $targets -UseFrameCue
        if ($target) { break }
        Start-Sleep -Milliseconds 500
    } while ([DateTime]::UtcNow -lt $deadline)
    $result.activeTargets = $targets
    if (-not $target) { throw 'The sample needs an extended non-primary target whose desktop rectangle is separate from all other targets.' }
    if ($targets | Where-Object { $_.BaseTechnology -in 15, 16, 17 -and $_.AdapterLuid -ne $target.AdapterLuid }) {
        throw 'Another indirect adapter is active.'
    }
    $result.target = $target
    $result.frameCue = [guid]::NewGuid().ToString('N')
    $window = [BackstageE0.PatternWindow]::new($target.Bounds, $result.frameCue)
    try {
        $measure = @{
            Window = $window
            Target = $target
            InstanceId = $instance
            CaptureKey = $captureKey
            CaptureDirectory = $captureDirectory
            Report = $result
            FrameWaitSeconds = $FrameWaitSeconds
        }
        foreach ($frame in (Measure-IddSampleFrames @measure -UseFrameCue)) {
            $frame.number = $frame.frameNumber
            $frame.path = Join-Path $captureDirectory $frame.filename
            $result.frames += $frame
        }
    } finally { $window.Dispose() }
}

$mutex = [Threading.Mutex]::new($false, 'Global\Backstage-E0-IddCx-Sample')
try { $locked = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $locked = $true }
if (-not $locked) { $mutex.Dispose(); throw 'An IddCx sample run is active.' }

try {
    if ($Mode -eq 'Prepare') {
        if (-not $PackageDirectory -or -not $KitRoot -or -not $CertificateExpiry -or
            $CertificateExpiry.ToUniversalTime() -le [DateTime]::UtcNow) {
            throw 'Supply the x64 package, local EWDK kit root and a future CertificateExpiry.'
        }
        if (Test-Path -LiteralPath $trial) { throw 'Choose a new trial directory.' }
        $build = Get-Content -LiteralPath (Join-Path $PackageDirectory 'package.json') -Raw | ConvertFrom-Json
        if ($build.platform -ne 'x64' -or $build.revision -ne $revision -or $build.kitVersion -ne '10.0.28000.0' -or
            $build.kitBuild -notmatch '\.28000\.(\d+)$' -or [int]$Matches[1] -lt 3231) {
            throw 'Use the x64 package built from the pinned sample with the 26H2 EWDK.'
        }
        $sourceInf = Join-Path $PackageDirectory "$driverName.inf"
        $sourceDll = Join-Path $PackageDirectory "$driverName.dll"
        if ((Get-FileHash -LiteralPath $sourceInf).Hash -ne $build.infSha256 -or
            (Get-FileHash -LiteralPath $sourceDll).Hash -ne $build.dllSha256) {
            throw 'The sample package differs from its build manifest.'
        }
        $reader = [IO.BinaryReader]::new([IO.File]::OpenRead((Resolve-Path -LiteralPath $sourceDll).Path))
        try {
            if ($reader.ReadUInt16() -ne 0x5a4d) { throw 'Missing PE DOS header.' }
            [void]$reader.BaseStream.Seek(0x3c, 'Begin')
            [void]$reader.BaseStream.Seek($reader.ReadUInt32(), 'Begin')
            if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) { throw 'Expected a native x64 DLL.' }
        } finally { $reader.Dispose() }

        $bin = Join-Path $KitRoot 'bin\10.0.28000.0'
        $signTool = (Resolve-Path -LiteralPath (Join-Path $bin 'x64\signtool.exe')).Path
        $inf2Cat = (Resolve-Path -LiteralPath (Join-Path $bin 'x86\Inf2Cat.exe')).Path
        New-Item -Path $packagePath -ItemType Directory | Out-Null
        Copy-Item -LiteralPath $sourceInf, $sourceDll -Destination $packagePath
        $testKey = $null
        try {
            $testKey = New-SelfSignedCertificate -Type CodeSigningCert -Subject "CN=Backstage E1 IddCx $([guid]::NewGuid())" -CertStoreLocation 'Cert:\CurrentUser\My' -KeyExportPolicy NonExportable -HashAlgorithm SHA256 -NotAfter $CertificateExpiry
            & $signTool sign /fd SHA256 /sha1 $testKey.Thumbprint (Join-Path $packagePath "$driverName.dll") | Out-Host
            if ($LASTEXITCODE -ne 0) { throw 'DLL signing failed.' }
            & $inf2Cat "/driver:$packagePath" /os:10_GE_X64 /uselocaltime | Out-Host
            if ($LASTEXITCODE -ne 0) { throw 'x64 catalog generation failed.' }
            & $signTool sign /fd SHA256 /sha1 $testKey.Thumbprint (Join-Path $packagePath "$driverName.cat") | Out-Host
            if ($LASTEXITCODE -ne 0) { throw 'Catalog signing failed.' }
            Export-Certificate -Cert $testKey -FilePath $certificatePath | Out-Null
        } finally {
            if ($testKey) { Remove-Item -LiteralPath "Cert:\CurrentUser\My\$($testKey.Thumbprint)" -DeleteKey }
        }
        Copy-Item -LiteralPath (Join-Path $PackageDirectory 'LICENSE.Microsoft.txt') -Destination $trial
        $state = [ordered]@{
            revision = $revision
            enumeration = if ($Enumeration) { $Enumeration } else { 'Software' }
            kit = $build.kitBuild
            thumbprint = $testKey.Thumbprint
            endsUtcTicks = $testKey.NotAfter.ToUniversalTime().Ticks
            computerName = $ExpectedComputerName
            machineGuid = $ExpectedMachineGuid.ToString()
            mac = $expectedMac
            infSha256 = $build.infSha256
            dllSha256 = (Get-FileHash -LiteralPath (Join-Path $packagePath "$driverName.dll")).Hash
            catSha256 = (Get-FileHash -LiteralPath (Join-Path $packagePath "$driverName.cat")).Hash
            publishedInf = $null
            deviceInstance = $null
            trustedStores = @()
        }
        Save-State
        Write-Host "Prepared x64 package and removed its private key. State: $statePath"
        return
    }

    $state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
    if ($state.revision -ne $revision -or $state.computerName -ne $ExpectedComputerName -or
        $state.machineGuid -ne $ExpectedMachineGuid.ToString() -or $state.mac -ne $expectedMac) {
        throw 'Trial metadata does not identify this approved guest and stock sample.'
    }
    Initialize-TrialEnumeration -TrialState $state -Requested $Enumeration
    $certificate = [Security.Cryptography.X509Certificates.X509Certificate2]::new($certificatePath)
    if ($certificate.Thumbprint -ne $state.thumbprint -or $certificate.Subject -notmatch '^CN=Backstage E1 IddCx ' -or
        $certificate.NotAfter.ToUniversalTime().Ticks -ne $state.endsUtcTicks) {
        throw 'Trial certificate does not match the recorded signer.'
    }
    # Older trial state did not record certificate or device ownership.
    if (-not $state.PSObject.Properties['deviceInstance']) { $state | Add-Member -NotePropertyName deviceInstance -NotePropertyValue $null }
    if (-not $state.PSObject.Properties['trustedStores']) { $state | Add-Member -NotePropertyName trustedStores -NotePropertyValue @() }
    if (@($state.trustedStores | Where-Object { $_ -notin $trialTrustStores }).Count) {
        throw 'Trial metadata lists an unexpected certificate store.'
    }
    $state.trustedStores = @($trialTrustStores | Where-Object { $_ -in $state.trustedStores })

    if ($Mode -eq 'Cleanup') {
        $cleanupErrors = @(Invoke-TrialCleanup -Stores $state.trustedStores)
        try {
            if (Test-Path -LiteralPath $captureKey) {
                $folder = Get-ItemPropertyValue -LiteralPath $captureKey -Name CaptureFolder
                if ($folder.StartsWith($trial.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
                    if ((Get-ItemPropertyValue -LiteralPath $graphicsKey -Name IddCxDebugCtrl -ErrorAction SilentlyContinue) -eq 0x2200) {
                        Remove-ItemProperty -LiteralPath $graphicsKey -Name IddCxDebugCtrl
                    }
                    Remove-Item -LiteralPath $captureKey
                }
            }
        } catch {
            $cleanupErrors += "Remove trial capture settings: $($_.Exception.Message)"
        }
        if ($cleanupErrors.Count) { throw ($cleanupErrors -join [Environment]::NewLine) }
        Write-Host 'The recorded trial device, package and signer entries are absent.'
        return
    }

    foreach ($file in $driverFiles) {
        $key = [IO.Path]::GetExtension($file).TrimStart('.') + 'Sha256'
        if ((Get-FileHash -LiteralPath (Join-Path $packagePath $file)).Hash -ne $state.$key) { throw "Changed trial file: $file." }
    }
    if (Test-Path -LiteralPath "Cert:\CurrentUser\My\$($state.thumbprint)") { throw 'Unexpected private signer store entry.' }

    $expired = [DateTime]::UtcNow -gt $certificate.NotAfter.ToUniversalTime()
    if ($expired -ne ($Mode -in 'ExpiredLoad', 'ExpiredReinstall') -or
        [DateTime]::UtcNow -lt $certificate.NotBefore.ToUniversalTime()) {
        throw 'The signer has the wrong validity for this trial.'
    }
    if ($Mode -eq 'ExpiredLoad' -and $os.LastBootUpTime.ToUniversalTime() -le $certificate.NotAfter.ToUniversalTime()) {
        throw 'Boot the disposable guest after expiration before testing the retained package.'
    }

    $session = (Get-Process -Id $PID).SessionId
    if ($session -eq 0 -or $session -ne [BackstageE0.Native]::WTSGetActiveConsoleSessionId() -or
        [BackstageE0.Native]::InputDesktopName() -ne 'Default' -or [Threading.Thread]::CurrentThread.GetApartmentState() -ne 'STA') {
        throw 'Run in the elevated, signed-in, unlocked console using -STA.'
    }
    $previousDpi = [BackstageE0.Native]::SetThreadDpiAwarenessContext([IntPtr](-4))
    if ($previousDpi -eq [IntPtr]::Zero) { throw 'Cannot set per-monitor DPI awareness.' }

    $available = @(Staged-Samples)
    if ($state.deviceInstance) { throw 'A previous trial recorded a sample device. Run Cleanup first.' }
    if ($Mode -eq 'ExpiredLoad') {
        Assert-StagedOwnership
        if ($available.Count -ne 1 -or $available[0].Driver -ne $state.publishedInf) { throw 'Other sample packages are present.' }
    } elseif ($state.publishedInf -or $available.Count) { throw 'A sample package is already staged.' }
    if (Test-Path -LiteralPath $captureKey) { throw 'Existing IddCx frame capture configuration.' }
    if ((Get-Item -LiteralPath $graphicsKey).GetValueNames() -contains 'IddCxDebugCtrl') { throw 'Existing IddCx debug control.' }
    $baseline = @([BackstageE0.Native]::ActiveTargets())
    if ($baseline.Count -ne 1 -or $baseline[0].BaseTechnology -in 15, 16, 17) { throw 'Expected one direct console display.' }
    $present = @(Get-CimInstance -ClassName Win32_PnPEntity -Filter 'Present = TRUE' | Where-Object {
        $_.HardwareID -icontains 'IddSampleDriver' -or $_.HardwareID -icontains 'ROOT\IddSampleDriver'
    })
    if ($present.Count) { throw 'A sample device is already present.' }
    if ($state.enumeration -eq 'Root') {
        Add-Type -Path (Join-Path $sampleProbeDirectory 'IddSample.RootDevice.cs') -ReferencedAssemblies 'System.dll'
        $previousInstances = @(Get-RootSamplePnpInstances | Select-Object -ExpandProperty InstanceId)
    } else {
        $previousInstances = @(Get-SamplePnpInstances | Select-Object -ExpandProperty InstanceId)
    }

    $run = Join-Path $trial "$Mode-$([guid]::NewGuid().ToString('N'))"
    $captureDirectory = Join-Path $run 'capture'
    New-Item -Path $captureDirectory -ItemType Directory | Out-Null
    $permissions = Get-Acl -LiteralPath $captureDirectory
    $localService = [Security.Principal.SecurityIdentifier]::new('S-1-5-19')
    $permissions.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($localService, 'Modify', 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
    Set-Acl -LiteralPath $captureDirectory -AclObject $permissions

    $result = [ordered]@{
        ok = $false
        phase = 'signerTrust'
        mode = $Mode
        enumeration = $state.enumeration
        secureBoot = $secureBoot
        testSigning = $testSigning
        codeIntegrityOptions = $integrity
        memoryIntegrity = $memoryIntegrity
        os = $os.Version
        bootUtc = $os.LastBootUpTime.ToUniversalTime().ToString('o')
        expiredSigner = $expired
        signerNotAfterUtc = $certificate.NotAfter.ToUniversalTime().ToString('o')
        thumbprint = $state.thumbprint
        infSha256 = $state.infSha256
        dllSha256 = $state.dllSha256
        catSha256 = $state.catSha256
        smartAppControl = Get-ItemPropertyValue -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' -Name VerifiedAndReputablePolicyState -ErrorAction SilentlyContinue
        baseline = $baseline
        frames = @()
        cleanupErrors = @()
    }
    if (Get-Command Get-MpComputerStatus -ErrorAction SilentlyContinue) {
        try {
            $result.defender = Get-MpComputerStatus | Select-Object AMServiceEnabled, AntivirusEnabled, RealTimeProtectionEnabled
        } catch { $result.defenderError = $_.Exception.Message }
    }

    $device = $rootDevice = $null
    $cleanupStores = [Collections.Generic.List[string]]::new()
    $keepTrustForReinstall = $false
    $captureOn = $debugOn = $false
    $startedAt = Get-Date
    try {
        if ($Mode -in 'ExpiredLoad', 'ExpiredReinstall') {
            foreach ($store in $state.trustedStores) { $cleanupStores.Add($store) }
            if ($cleanupStores.Count -ne $trialTrustStores.Count -or
                @(Get-ExistingTrialTrustStores -Stores $cleanupStores).Count -ne $trialTrustStores.Count) {
                throw 'The original recorded signer trust is missing. Use a retained trial created by this script.'
            }
            $keepTrustForReinstall = $Mode -eq 'ExpiredLoad'
        } else {
            Add-Type -Path (Join-Path $PSScriptRoot 'IddSample.CertificateStore.cs')
            Add-TrialTrust -AcquiredStores $cleanupStores
        }
        $signature = Get-AuthenticodeSignature -LiteralPath (Join-Path $packagePath "$driverName.cat")
        $result.catalogTrust = $signature.Status.ToString()

        if ($Mode -ne 'ExpiredLoad') {
            $result.phase = 'stage'
            $inf = Join-Path $packagePath "$driverName.inf"
            $state.publishedInf = [BackstageE0.Native]::StagePackage($inf)
            Save-State
            Assert-StagedOwnership
        }
        $result.publishedInf = $state.publishedInf
        $result.phase = 'enumerate'
        New-Item -Path $captureKey | Out-Null
        $captureOn = $true
        $captureSettings = @{ TriggerUniqueness = 0; CaptureCount = 6; SkipFrames = 1; ScaleFactor = 100; CaptureSessionID = 0 }
        foreach ($name in $captureSettings.Keys) {
            New-ItemProperty -LiteralPath $captureKey -Name $name -PropertyType DWord -Value $captureSettings[$name] | Out-Null
        }
        New-ItemProperty -LiteralPath $captureKey -Name CaptureFolder -PropertyType String -Value $captureDirectory | Out-Null
        New-ItemProperty -LiteralPath $graphicsKey -Name IddCxDebugCtrl -PropertyType DWord -Value 0x2200 | Out-Null
        $debugOn = $true

        if ($state.enumeration -eq 'Root') {
            $rootDevice = [BackstageE0.RootSampleDevice]::new()
            Assert-NewRootSamplePnpInstance -InstanceId $rootDevice.RequestedInstance -PreviousInstances $previousInstances
            $installedInf = Join-Path $env:windir "INF\$($state.publishedInf)"
            $rootDevice.Open($installedInf, [Action[string]]{
                param([string]$OwnedInstance)

                # SetupAPI has successfully created this exact ID but has yet to register it.
                $state.deviceInstance = $OwnedInstance
                Save-State
            })
        } else {
            $device = [BackstageE0.SampleDevice]::new()
            $device.Open()
            $state.deviceInstance = Resolve-NewSamplePnpInstance -Device $device -PreviousInstances $previousInstances
            Save-State
        }
        $result.device = $state.deviceInstance
        $deadline = [DateTime]::UtcNow.AddSeconds(20)
        do {
            $deviceInf = Get-PnpDeviceProperty -InstanceId $result.device -KeyName DEVPKEY_Device_DriverInfPath -ErrorAction SilentlyContinue
            $problem = Get-PnpDeviceProperty -InstanceId $result.device -KeyName DEVPKEY_Device_ProblemCode -ErrorAction SilentlyContinue
            $ready = $deviceInf -and $deviceInf.Data -eq $state.publishedInf -and $problem -and $problem.Data -eq 0
            if (-not $ready) { Start-Sleep -Milliseconds 250 }
        } while (-not $ready -and [DateTime]::UtcNow -lt $deadline)
        $result.pnpProblemCode = if ($problem) { $problem.Data } else { $null }
        if (-not $ready) {
            throw "The sample devnode failed to start with $($state.publishedInf), problem $($result.pnpProblemCode)."
        }

        $result.phase = 'capture'
        Test-Frames $result.device $captureDirectory
        $result.phase = 'verified'
        $result.ok = $true
    } catch {
        $result.error = $_.Exception.Message
        throw
    } finally {
        if ($debugOn) {
            try { Remove-ItemProperty -LiteralPath $graphicsKey -Name IddCxDebugCtrl }
            catch { $result.cleanupErrors += $_.Exception.Message }
        }
        if ($captureOn) {
            try { Remove-Item -LiteralPath $captureKey }
            catch { $result.cleanupErrors += $_.Exception.Message }
        }
        if ($device) {
            try { $device.Dispose() }
            catch { $result.cleanupErrors += $_.Exception.Message }
            $result.deviceCreation = Get-SampleDeviceCreation $device
            if (-not $state.deviceInstance) {
                try {
                    $state.deviceInstance = Resolve-NewSamplePnpInstance -Device $device -PreviousInstances $previousInstances
                    if ($state.deviceInstance) {
                        $result.device = $state.deviceInstance
                        Save-State
                    }
                } catch { $result.cleanupErrors += $_.Exception.Message }
            }
        }
        if ($rootDevice) {
            $result.deviceCreation = Get-RootSampleDeviceCreation $rootDevice
            if ($rootDevice.OwnsCandidate) {
                $result.device = $rootDevice.RequestedInstance
                $state.deviceInstance = $rootDevice.RequestedInstance
            }
        }
        $keepPackageForExpiry = $RetainForExpiry -and $result.ok -and -not $result.cleanupErrors.Count
        $keepTrustForReinstall = $keepTrustForReinstall -and -not $result.cleanupErrors.Count
        $result.cleanupErrors += @(Invoke-TrialCleanup -Stores $cleanupStores `
            -KeepPackageForExpiry:$keepPackageForExpiry -KeepTrustForReinstall:$keepTrustForReinstall)
        if ($device -or $rootDevice) {
            try { Wait-RestoredDisplayTopology -Baseline $baseline -Report $result }
            catch {
                $result.cleanupErrors += $_.Exception.Message
                if (($keepPackageForExpiry -or $keepTrustForReinstall) -and ($state.publishedInf -or $state.trustedStores.Count)) {
                    $result.cleanupErrors += @(Invoke-TrialCleanup -Stores $cleanupStores)
                }
            }
        }
        [void][BackstageE0.Native]::SetThreadDpiAwarenessContext($previousDpi)
        $result.retainedInf = $state.publishedInf
        try {
            $result.retainedSignerStores = @(Get-ExistingTrialTrustStores -Stores $state.trustedStores)
            $result.retainedSignerTrust = $result.retainedSignerStores.Count -eq $trialTrustStores.Count
        } catch {
            $result.cleanupErrors += "Inspect recorded signer trust: $($_.Exception.Message)"
        }
        if ($result.cleanupErrors.Count) { $result.ok = $false }
        foreach ($provider in 'Microsoft-Windows-CodeIntegrity/Operational', 'Microsoft-Windows-Windows Defender/Operational') {
            $events = Get-WinEvent -FilterHashtable @{ LogName = $provider; StartTime = $startedAt } -ErrorAction SilentlyContinue |
                Where-Object { $_.Message -match 'IddSampleDriver|Backstage E1 IddCx' } |
                Select-Object TimeCreated, Id, Message
            $result[$provider] = @($events)
        }
        $resultFile = Join-Path $run 'result.json'
        $result | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $resultFile -Encoding UTF8
        Write-Host "E1 result: $resultFile"
    }
    if (-not $result.ok) { throw 'The trial did not cleanly finish. See result.json.' }
} finally {
    $mutex.ReleaseMutex()
    $mutex.Dispose()
}
