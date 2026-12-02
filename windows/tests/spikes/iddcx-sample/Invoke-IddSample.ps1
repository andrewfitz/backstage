#Requires -Version 5.1
#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageDirectory,
    [Parameter(Mandatory)][string]$ExpectedComputerName,
    [Parameter(Mandatory)][guid]$ExpectedMachineGuid,
    [Parameter(Mandatory)][ValidatePattern('^(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}$')][string]$ExpectedMacAddress,
    [string]$KitRoot,
    [ValidateSet('Software', 'Root')][string]$Enumeration = 'Software',
    [switch]$UseFrameCue,
    [ValidateRange(10, 120)][int]$DisplayWaitSeconds = 30
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'IddSample.Device.ps1')
if ($env:COMPUTERNAME -ne $ExpectedComputerName -or
    [guid](Get-ItemPropertyValue -Path 'HKLM:\SOFTWARE\Microsoft\Cryptography' -Name MachineGuid) -ne $ExpectedMachineGuid) {
    throw 'The active host does not match the intended disposable guest.'
}
# A disk clone can share Windows' name and MachineGuid with the original VM.
$expectedMac = $ExpectedMacAddress -replace '[:-]'
$guestNic = @(Get-CimInstance -ClassName Win32_NetworkAdapter | Where-Object {
    $_.MACAddress -and ($_.MACAddress -replace '[:-]') -eq $expectedMac
})
if ($guestNic.Count -ne 1) { throw 'The intended disposable guest NIC is missing.' }
$computer = Get-CimInstance -ClassName Win32_ComputerSystem
$os = Get-CimInstance -ClassName Win32_OperatingSystem
if ($computer.Manufacturer -notmatch 'QEMU|UTM|Apple' -or $computer.Model -notmatch 'QEMU|UTM|Virtual Machine' -or
    $os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 26100) {
    throw "Expected a QEMU/UTM Windows 11 guest, build 26100+. Found $($computer.Manufacturer), $($computer.Model), build $($os.BuildNumber)."
}
if ((Confirm-SecureBootUEFI) -ne $false) { throw 'Secure Boot must already be off for this ARM64 test run.' }
if ([Threading.Thread]::CurrentThread.GetApartmentState() -ne 'STA') { throw 'Start Windows PowerShell with -STA.' }

Add-Type -AssemblyName WindowsBase, PresentationCore, System.Xaml
$nativeReferences = @('System.dll', 'System.Drawing.dll', 'System.Windows.Forms.dll',
    [System.Windows.Int32Rect].Assembly.Location, [System.Windows.Media.Imaging.WmpBitmapDecoder].Assembly.Location,
    [System.Xaml.XamlReader].Assembly.Location)
Add-Type -Path (Join-Path $PSScriptRoot 'IddSample.Native.cs') -ReferencedAssemblies $nativeReferences
if ($Enumeration -eq 'Root') {
    Add-Type -Path (Join-Path $PSScriptRoot 'IddSample.RootDevice.cs') -ReferencedAssemblies 'System.dll'
}
if (-not [BackstageE0.Native]::IsNativeArm64()) { throw 'Run the native ARM64 Windows PowerShell in the ARM64 guest.' }
$integrity = [BackstageE0.Native]::CodeIntegrityOptions()
if (($integrity -band 2) -eq 0) { throw 'The running boot must have Code Integrity TESTSIGN enabled.' }
$session = (Get-Process -Id $PID).SessionId
if ($session -eq 0 -or $session -ne [BackstageE0.Native]::WTSGetActiveConsoleSessionId() -or
    [BackstageE0.Native]::InputDesktopName() -ne 'Default') {
    throw 'Run in the signed-in, unlocked console session.'
}
# DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 keeps probe coordinates in physical pixels.
$previousDpiContext = [BackstageE0.Native]::SetThreadDpiAwarenessContext([IntPtr](-4))
if ($previousDpiContext -eq [IntPtr]::Zero) { throw 'Cannot set per-monitor DPI awareness for the probe.' }

function Invoke-Native {
    param([string]$Program, [string[]]$Arguments)
    & $Program @Arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "$Program exited with code $LASTEXITCODE." }
}

function Assert-FrameCuePlacement($window, $target) {
    $offset = [BackstageE0.PatternWindow]::Offset
    $edge = [BackstageE0.PatternWindow]::Edge
    $expected = [Drawing.Rectangle]::new($target.Bounds.X + $offset, $target.Bounds.Y + $offset, $edge, $edge)
    $actual = $window.RectangleToScreen($window.ClientRectangle)
    if (-not $actual.Equals($expected)) { throw "The cue's client bounds moved. Expected $expected. Found $actual." }
}

function Wait-Frame($window, $target, [int]$phase) {
    $fingerprint = '^(?<target>S0_Ad(?<luid>[0-9a-f]{1,16})_T(?<index>[0-9a-f]+))_Frame(?<frame>\d+)_\d+_\d+\.(?<format>png|jxr)$'
    if ($UseFrameCue) { Assert-FrameCuePlacement $window $target }
    $window.PaintFrame($phase)
    New-ItemProperty -LiteralPath $captureKey -Name TriggerUniqueness -PropertyType DWord -Value ($phase + 1) -Force | Out-Null
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    do {
        if ($UseFrameCue) { Assert-FrameCuePlacement $window $target }
        $window.PaintFrame($phase)
        $matchedFrame = $null
        foreach ($file in Get-ChildItem -LiteralPath $captureDirectory -File) {
            if ($file.Name -notmatch $fingerprint) { continue }
            $targetKey = $Matches.target
            $dumpAdapterLuid = [Convert]::ToUInt64($Matches.luid, 16)
            $dumpTargetIndex = $Matches.index
            $format = $Matches.format
            $frameNumber = [uint64]$Matches.frame
            if ($targetKey -notin $report.observedDumpTargets) { $report.observedDumpTargets += $targetKey }
            if (-not $UseFrameCue -and $dumpAdapterLuid -ne $target.AdapterLuid) { continue }
            $otherDumpTarget = $phase -eq 1 -and $targetKey -ne $firstFrame.target
            if ($phase -eq 1 -and -not $otherDumpTarget -and $frameNumber -le $firstFrame.frameNumber) { continue }
            if (-not $UseFrameCue -and $otherDumpTarget) { continue }
            try {
                $matchesPattern = $window.MatchesCapturedFrame($file.FullName, $phase, $target.Bounds.Width, $target.Bounds.Height)
                if (-not $matchesPattern -and $otherDumpTarget) {
                    # An earlier phase can finish writing after the first target was selected.
                    $matchesPattern = $window.MatchesCapturedFrame($file.FullName, 0, $target.Bounds.Width, $target.Bounds.Height)
                }
            } catch [System.Management.Automation.MethodInvocationException] {
                # A newly observed dump can still be getting written.
                $report.lastCaptureDecodeError = $_.Exception.GetBaseException().Message
                continue
            }
            if (-not $matchesPattern) { continue }
            if (($matchedFrame -and $targetKey -ne $matchedFrame.target) -or $otherDumpTarget) {
                throw "The cue appeared under a different IddCx dump target: $targetKey."
            }
            if (-not $matchedFrame) {
                $matchedFrame = [ordered]@{
                    target = $targetKey
                    dumpAdapterLuid = ('0x{0:X}' -f $dumpAdapterLuid)
                    dumpTargetIndex = $dumpTargetIndex
                    format = $format
                    frameNumber = $frameNumber
                    filename = $file.Name
                    sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
                }
            }
            if (-not $UseFrameCue) { return $matchedFrame }
        }
        if ($matchedFrame) { return $matchedFrame }
        Start-Sleep -Milliseconds 85
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "No matching IddCx swap-chain image for phase $phase. CCD adapter $($report.ccdAdapterLuid). Observed dump targets: $($report.observedDumpTargets -join ', ')."
}

$package = (Resolve-Path -LiteralPath $PackageDirectory).Path
$metadata = Get-Content -LiteralPath (Join-Path $package 'package.json') -Raw | ConvertFrom-Json
if ($metadata.revision -ne '39e0588ea6fed6b58ae127f3ffed33c9ef7d0b98' -or $metadata.platform -ne 'ARM64' -or
    $metadata.kitVersion -notmatch '^10\.0\.28000\.\d+$' -or
    $metadata.kitBuild -notmatch '\.28000\.(\d+)$' -or [int]$Matches[1] -lt 3231) {
    throw 'Use the ARM64 stock sample package built with the pinned source and 28000 EWDK.'
}
foreach ($file in 'inf', 'dll') {
    $sha256 = (Get-FileHash -LiteralPath (Join-Path $package "IddSampleDriver.$file")).Hash
    $property = $file + 'Sha256'
    if ($sha256 -ne $metadata.$property) { throw "Package $file differs from the build manifest." }
}
# Verify the DLL PE machine field independently of the manifest.
$reader = [IO.BinaryReader]::new([IO.File]::OpenRead((Join-Path $package 'IddSampleDriver.dll')))
try {
    if ($reader.ReadUInt16() -ne 0x5a4d) { throw 'Missing DOS header.' }
    [void]$reader.BaseStream.Seek(0x3c, 'Begin')
    $pe = $reader.ReadUInt32()
    [void]$reader.BaseStream.Seek($pe, 'Begin')
    if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0xaa64) { throw 'Expected a native ARM64 DLL.' }
} finally { $reader.Dispose() }

if (-not $KitRoot) { $KitRoot = $metadata.kitRoot }
$bin = Join-Path $KitRoot "bin\$($metadata.kitVersion)"
$signTool = 'arm64', 'x64', 'x86' | ForEach-Object { Join-Path $bin "$_\signtool.exe" } |
    Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
$inf2Cat = 'x64', 'x86', 'arm64' | ForEach-Object { Join-Path $bin "$_\Inf2Cat.exe" } |
    Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $signTool -or -not $inf2Cat) { throw "Cannot locate SignTool and Inf2Cat under $bin." }

$graphicsKey = 'HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers'
$captureKey = Join-Path $graphicsKey 'IddCxFrameCapture'
$mutex = [Threading.Mutex]::new($false, 'Global\Backstage-E0-IddCx-Sample')
try { $ownsMutex = $mutex.WaitOne(0) }
catch [Threading.AbandonedMutexException] { $ownsMutex = $true }
if (-not $ownsMutex) { $mutex.Dispose(); throw 'The IddCx E0 probe is already running.' }

$report = [ordered]@{
    ok = $false
    phase = 'preflight'
    platform = 'ARM64'
    enumeration = $Enumeration
    os = $os.Version
    kit = $metadata.kitBuild
    kitVersion = $metadata.kitVersion
    sourceRevision = $metadata.revision
    sourceDriverSha256 = $metadata.dllSha256
    codeIntegrityOptions = ('0x{0:X}' -f $integrity)
    consoleSession = $session
    cleanupErrors = @()
}
$runId = [guid]::NewGuid().ToString('N')
$runDirectory = Join-Path $env:ProgramData "Backstage-E0-IddCx-$runId"
$reportPath = Join-Path $runDirectory 'result.json'
$device = $rootDevice = $window = $cert = $published = $firstFrame = $ownedInstance = $null
$captureOn = $debugCtrlOn = $false
try {
    if (Test-Path -LiteralPath $captureKey) { throw 'Existing IddCx frame capture configuration. Start from a clean test guest.' }
    if ((Get-Item -LiteralPath $graphicsKey).GetValueNames() -contains 'IddCxDebugCtrl') {
        throw 'Existing IddCx debug configuration. Start from a clean test guest.'
    }
    $staged = @(Get-WindowsDriver -Online | Where-Object {
        $_.OriginalFileName -and (Split-Path $_.OriginalFileName -Leaf) -ieq 'IddSampleDriver.inf'
    })
    if ($staged.Count) { throw 'A Microsoft sample package is already staged.' }
    $present = @(Get-CimInstance -ClassName Win32_PnPEntity -Filter 'Present = TRUE' | Where-Object {
        $_.HardwareID -icontains 'IddSampleDriver' -or $_.HardwareID -icontains 'ROOT\IddSampleDriver'
    })
    if ($present.Count) { throw 'A previous Microsoft sample device is present.' }
    $previousInstances = if ($Enumeration -eq 'Root') {
        @(Get-RootSamplePnpInstances | Select-Object -ExpandProperty InstanceId)
    } else {
        @(Get-SamplePnpInstances | Select-Object -ExpandProperty InstanceId)
    }

    $report.baselineTargets = @([BackstageE0.Native]::ActiveTargets())
    if ($report.baselineTargets.Count -ne 1 -or $report.baselineTargets[0].BaseTechnology -in 15, 16, 17) {
        throw 'Expected one direct guest console display before plugging in the sample.'
    }
    $report.videoControllers = @(Get-CimInstance -ClassName Win32_VideoController |
        Select-Object Name, AdapterCompatibility, DriverVersion)

    New-Item -ItemType Directory -Path $runDirectory | Out-Null
    Write-Host "E0 evidence: $runDirectory"
    $signingDirectory = Join-Path $runDirectory 'signed'
    $captureDirectory = Join-Path $runDirectory 'capture'
    New-Item -ItemType Directory -Path $signingDirectory, $captureDirectory | Out-Null
    # WUDF runs under LocalService. Limit its access to the frame-dump subdirectory.
    $acl = Get-Acl -LiteralPath $captureDirectory
    $localService = [Security.Principal.SecurityIdentifier]::new('S-1-5-19')
    $rule = [Security.AccessControl.FileSystemAccessRule]::new($localService, 'Modify',
        'ContainerInherit,ObjectInherit', 'None', 'Allow')
    $acl.AddAccessRule($rule)
    Set-Acl -LiteralPath $captureDirectory -AclObject $acl

    $report.phase = 'sign'
    $inf = Join-Path $signingDirectory 'IddSampleDriver.inf'
    $dll = Join-Path $signingDirectory 'IddSampleDriver.dll'
    $cat = Join-Path $signingDirectory 'IddSampleDriver.cat'
    $packageFiles = (Join-Path $package 'IddSampleDriver.inf'), (Join-Path $package 'IddSampleDriver.dll')
    Copy-Item -LiteralPath $packageFiles -Destination $signingDirectory
    $certificateParameters = @{
        Type = 'CodeSigningCert'
        Subject = "CN=Backstage E0 IddCx $runId"
        CertStoreLocation = 'Cert:\CurrentUser\My'
        KeyExportPolicy = 'NonExportable'
        HashAlgorithm = 'SHA256'
        NotAfter = (Get-Date).AddDays(2)
    }
    $cert = New-SelfSignedCertificate @certificateParameters
    $report.certificateThumbprint = $cert.Thumbprint
    $report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $reportPath -Encoding UTF8
    Invoke-Native $signTool @('sign', '/fd', 'SHA256', '/sha1', $cert.Thumbprint, $dll)
    Invoke-Native $inf2Cat @("/driver:$signingDirectory", '/os:10_GE_ARM64', '/uselocaltime')
    Invoke-Native $signTool @('sign', '/fd', 'SHA256', '/sha1', $cert.Thumbprint, $cat)
    $cer = Join-Path $runDirectory 'local-test.cer'
    Export-Certificate -Cert $cert -FilePath $cer | Out-Null
    foreach ($store in 'Root', 'TrustedPublisher') {
        Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null
    }
    Invoke-Native $signTool @('verify', '/pa', '/c', $cat, $inf)
    Invoke-Native $signTool @('verify', '/pa', '/c', $cat, $dll)
    Remove-Item -LiteralPath "Cert:\CurrentUser\My\$($cert.Thumbprint)" -DeleteKey

    $report.phase = 'stage'
    $published = [BackstageE0.Native]::StagePackage($inf)
    if ($published -notmatch '^oem\d+\.inf$') { throw "Unexpected published INF name: $published" }
    $report.publishedInf = $published
    $report.infSha256 = $metadata.infSha256
    $report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $reportPath -Encoding UTF8
    Write-Host "Staged $published"

    # Set up the debug overlay before WUDF loads the driver. The zero trigger leaves capture off.
    New-Item -Path $captureKey | Out-Null
    $captureOn = $true
    $parameters = @{ TriggerUniqueness = 0; CaptureCount = 6; SkipFrames = 1; ScaleFactor = 100; CaptureSessionID = 0 }
    foreach ($name in $parameters.Keys) {
        New-ItemProperty -LiteralPath $captureKey -Name $name -PropertyType DWord -Value $parameters[$name] | Out-Null
    }
    New-ItemProperty -LiteralPath $captureKey -Name CaptureFolder -PropertyType String -Value $captureDirectory | Out-Null
    New-ItemProperty -LiteralPath $graphicsKey -Name IddCxDebugCtrl -PropertyType DWord -Value 0x2200 | Out-Null
    $debugCtrlOn = $true

    $report.phase = 'enumerate'
    if ($Enumeration -eq 'Root') {
        $installedInf = Join-Path $env:windir "INF\$published"
        if ((Get-FileHash -LiteralPath $installedInf).Hash -ne $metadata.infSha256) {
            throw "Published INF $published differs from the sample INF. Refusing to bind it."
        }
        $rootDevice = [BackstageE0.RootSampleDevice]::new()
        Assert-NewRootSamplePnpInstance -InstanceId $rootDevice.RequestedInstance -PreviousInstances $previousInstances
        $report.deviceCreation = Get-RootSampleDeviceCreation $rootDevice
        $report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $reportPath -Encoding UTF8
        $rootDevice.Open($installedInf)
        $ownedInstance = $rootDevice.InstanceId
        $report.deviceCreation = Get-RootSampleDeviceCreation $rootDevice
    } else {
        $device = [BackstageE0.SampleDevice]::new()
        $report.deviceCreation = Get-SampleDeviceCreation $device
        $report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $reportPath -Encoding UTF8
        $device.Open()
        $ownedInstance = Resolve-NewSamplePnpInstance -Device $device -PreviousInstances $previousInstances
        $report.deviceCreation = Get-SampleDeviceCreation $device
    }
    $report.device = $ownedInstance
    $report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $reportPath -Encoding UTF8
    Write-Host "Enumerated $ownedInstance"
    $deadline = [DateTime]::UtcNow.AddSeconds($DisplayWaitSeconds)
    do {
        $report.activeTargets = @([BackstageE0.Native]::ActiveTargets())
        $target = Get-ExtendedSampleTarget -InstanceId $ownedInstance -Targets $report.activeTargets -UseFrameCue:$UseFrameCue
        if ($target) { break }
        Start-Sleep -Milliseconds 500
    } while ([DateTime]::UtcNow -lt $deadline)
    $report.pnp = @(Get-PnpDevice -InstanceId $ownedInstance |
        Select-Object InstanceId, Status, Class, FriendlyName)
    $driverInf = Get-PnpDeviceProperty -InstanceId $ownedInstance -KeyName DEVPKEY_Device_DriverInfPath
    $problem = Get-PnpDeviceProperty -InstanceId $ownedInstance -KeyName DEVPKEY_Device_ProblemCode
    $report.pnpProblemCode = $problem.Data
    if ($driverInf.Data -ne $published -or $problem.Data -ne 0) {
        throw "Sample devnode did not start with $published. Active INF $($driverInf.Data), problem $($problem.Data)."
    }
    if (-not $target) {
        if ($UseFrameCue) { throw 'The sample needs an extended non-primary target whose desktop rectangle is separate from all other targets.' }
        throw 'The sample needs exactly one active target, extended and non-primary. Check Display Settings topology.'
    }
    $report.target = $target
    if ($report.activeTargets | Where-Object {
        $_.BaseTechnology -in 15, 16, 17 -and $_.AdapterLuid -ne $target.AdapterLuid
    }) {
        throw 'Another indirect adapter is active. IddCx debug capture applies to the entire console.'
    }

    $report.phase = 'capture'
    $report.ccdAdapterLuid = ('0x{0:X}' -f $target.AdapterLuid)
    $report.observedDumpTargets = @()
    $frameCue = if ($UseFrameCue) { $runId }
    if ($UseFrameCue) { $report.frameCue = $frameCue }
    $window = [BackstageE0.PatternWindow]::new($target.Bounds, $frameCue)
    $window.Show()
    Assert-SampleTargetUnchanged -Target $target -InstanceId $ownedInstance -UseFrameCue:$UseFrameCue
    $firstFrame = Wait-Frame $window $target 0
    Assert-SampleTargetUnchanged -Target $target -InstanceId $ownedInstance -UseFrameCue:$UseFrameCue
    $secondFrame = Wait-Frame $window $target 1
    Assert-SampleTargetUnchanged -Target $target -InstanceId $ownedInstance -UseFrameCue:$UseFrameCue
    if ($UseFrameCue) { Assert-FrameCuePlacement $window $target }
    if ($firstFrame.sha256 -eq $secondFrame.sha256) { throw 'The two pattern frames have the same digest.' }
    $frameFiles = (Join-Path $captureDirectory $firstFrame.filename), (Join-Path $captureDirectory $secondFrame.filename)
    Move-Item -LiteralPath $frameFiles -Destination $runDirectory
    $report.frames = @($firstFrame, $secondFrame)
    $report.phase = 'verified'
    $report.ok = $true
} catch {
    $report.error = $_.Exception.Message
    throw
} finally {
    if ($window) {
        try { $window.Dispose() }
        catch { $report.cleanupErrors += $_.Exception.Message }
    }
    [void][BackstageE0.Native]::SetThreadDpiAwarenessContext($previousDpiContext)
    if ($debugCtrlOn) {
        try { Remove-ItemProperty -LiteralPath $graphicsKey -Name IddCxDebugCtrl }
        catch { $report.cleanupErrors += $_.Exception.Message }
    }
    if ($captureOn) {
        try { Remove-Item -LiteralPath $captureKey }
        catch { $report.cleanupErrors += $_.Exception.Message }
    }
    if ($device) {
        try { $device.Dispose() }
        catch { $report.cleanupErrors += $_.Exception.Message }
        $report.deviceCreation = Get-SampleDeviceCreation $device
        if (-not $ownedInstance) {
            try {
                $ownedInstance = Resolve-NewSamplePnpInstance -Device $device -PreviousInstances $previousInstances
                $report.device = $ownedInstance
            } catch { $report.cleanupErrors += $_.Exception.Message }
        }
    }
    if ($rootDevice) {
        $report.deviceCreation = Get-RootSampleDeviceCreation $rootDevice
        if ($rootDevice.OwnsCandidate) {
            $ownedInstance = $rootDevice.RequestedInstance
            $report.device = $ownedInstance
        }
    }
    if ($ownedInstance) {
        try {
            if ($Enumeration -eq 'Root') {
                Remove-RootSamplePnpInstance -InstanceId $ownedInstance -PreviousInstances $previousInstances
            } else {
                Remove-SamplePnpInstance -InstanceId $ownedInstance
            }
        }
        catch { $report.cleanupErrors += $_.Exception.Message }
    }
    if ($published -match '^oem\d+\.inf$') {
        try {
            $installedInf = Join-Path $env:windir "INF\$published"
            if ((Get-FileHash -LiteralPath $installedInf).Hash -ne $metadata.infSha256) {
                throw "Published INF $published changed, refusing to remove it."
            }
            Invoke-Native (Join-Path $env:windir 'System32\pnputil.exe') @('/delete-driver', $published)
            if (Test-Path -LiteralPath $installedInf) { throw "Published INF $published still exists." }
        } catch { $report.cleanupErrors += $_.Exception.Message }
    }
    if ($cert) {
        foreach ($store in 'LocalMachine\TrustedPublisher', 'LocalMachine\Root', 'CurrentUser\My') {
            try {
                $entry = "Cert:\$store\$($cert.Thumbprint)"
                if (Test-Path -LiteralPath $entry) {
                    if ($store -eq 'CurrentUser\My') { Remove-Item -LiteralPath $entry -DeleteKey }
                    else { Remove-Item -LiteralPath $entry }
                }
            } catch { $report.cleanupErrors += $_.Exception.Message }
        }
    }
    if ($ownedInstance) {
        try { Wait-RestoredDisplayTopology -Baseline $report.baselineTargets -Report $report }
        catch { $report.cleanupErrors += $_.Exception.Message }
    }
    if ($report.cleanupErrors.Count) {
        $report.ok = $false
        Write-Warning ($report.cleanupErrors -join [Environment]::NewLine)
    }
    $mutex.ReleaseMutex()
    $mutex.Dispose()
    if (Test-Path -LiteralPath $runDirectory) {
        $report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $reportPath -Encoding UTF8
        Write-Host "E0 result: $reportPath"
    }
}
if ($report.cleanupErrors.Count) { throw 'The probe left cleanup work. See result.json.' }
