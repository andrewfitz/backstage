#Requires -Version 5.1
#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$TrustedBundle,
    [Parameter(Mandatory)][hashtable]$PinnedInputs,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$ArchiveSha256,
    [Parameter(Mandatory)][string]$RunDirectory,
    [Parameter(Mandatory)][string]$KitRoot,
    [Parameter(Mandatory)][ValidatePattern('^10\.0\.\d+\.\d+$')][string]$KitVersion,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$ExpectedSignToolSha256,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-f]{64}$')][string]$ExpectedInf2CatSha256,
    [Parameter(Mandatory)][ValidatePattern('^[a-z0-9][a-z0-9_-]{0,14}$')][string]$ExpectedComputerName,
    [Parameter(Mandatory)][guid]$ExpectedMachineGuid,
    [Parameter(Mandatory)][ValidatePattern('^(?:[0-9a-f]{12}|(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2})$')][string]$ExpectedMacAddress,
    [ValidateRange(45, 1200)][int]$TaskWaitSeconds = 420,
    [switch]$FirstPartyE1,
    [switch]$X64FirstPartyE1,
    [switch]$X64Q35LeaseOnly,
    [ValidatePattern('^[0-9a-f]{64}$')][string]$X64ToolManifestSha256,
    [ValidatePattern('^[0-9a-f]{64}$')][string]$X64Q35ProofSha256,
    [switch]$FirstPartyE1Doctor,
    [switch]$E8PreShow,
    [hashtable]$E3CursorPin,
    [hashtable]$E3FocusPin,
    [ValidateScript({ $_ -eq 0 -or ($_ -ge 30 -and $_ -le 600) })][int]$ScaleSettingsSeconds = 0
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($X64Q35LeaseOnly -and (-not $X64FirstPartyE1 -or -not $X64Q35ProofSha256)) {
    throw 'The lease-only trial requires stock-policy x64 E1 and the independent Q35 proof.'
}
$frameCaptureEnabled = $FirstPartyE1 -and -not $X64Q35LeaseOnly
if ((($X64ToolManifestSha256 -or $X64Q35ProofSha256) -and -not $X64FirstPartyE1) -or
    ($X64FirstPartyE1 -and (-not $FirstPartyE1 -or $FirstPartyE1Doctor -or $E8PreShow -or $E3CursorPin -or $E3FocusPin))) {
    throw 'The stock-policy x64 route requires the first-party E1 frame exercise.'
}
$platform = if ($X64FirstPartyE1) { 'x64' } else { 'ARM64' }
$machineType = if ($X64FirstPartyE1) { 0x8664 } else { 0xaa64 }
if ($FirstPartyE1Doctor -and -not $FirstPartyE1) { throw 'FirstPartyE1Doctor requires FirstPartyE1.' }
if ($FirstPartyE1 -and $PSBoundParameters.ContainsKey('E3CursorPin')) {
    throw 'Select only one protected first-party E1 or E3 exercise.'
}
if ($E3FocusPin -and ($FirstPartyE1 -or $E8PreShow -or $E3CursorPin)) {
    throw 'Select the protected E3 focus exercise separately.'
}
if ($E8PreShow -and ($FirstPartyE1 -or $PSBoundParameters.ContainsKey('E3CursorPin'))) {
    throw 'Select the protected E8 fixture separately.'
}
if ($ScaleSettingsSeconds -gt 0) {
    if ($FirstPartyE1 -or $X64FirstPartyE1 -or $E8PreShow -or $PSBoundParameters.ContainsKey('E3CursorPin') -or $E3FocusPin) {
        throw 'Select the protected Settings scale trial separately.'
    }
    if ($TaskWaitSeconds -lt $ScaleSettingsSeconds + 90) {
        throw 'The console task deadline needs 90 seconds beyond the Settings observation window.'
    }
}
$entry = Join-Path $TrustedBundle 'Invoke-ArmE2.ps1'
$run = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($RunDirectory)
if ($TrustedBundle -ine "$run.inputs" -or $PSCommandPath -ine $entry -or
    (Split-Path $run) -ine [Environment]::GetFolderPath('ProgramFiles')) {
    throw 'Start the elevated trial through the trusted bootstrap.'
}
Assert-TrustedDirectory ([IO.DirectoryInfo]::new($TrustedBundle)) $false
$inputNames = @('Invoke-ArmE2.ps1', 'Run-ArmE2Console.ps1', 'IddSample.Native.cs',
    'backstage-display-probe.exe', 'control-contract.exe', 'BackstageDisplay.inf', 'BackstageDisplay.dll')
$x64Sources = [ordered]@{
    'Install-BackstageDisplayX64.ps1' = 'driver'
    'Test-BackstageDisplayX64Package.ps1' = 'driver'
    'WindowsTestContext.ps1' = 'scripts'
    'IddSample.Trust.ps1' = 'tests\spikes\iddcx-x64-signing'
    'IddSample.CertificateStore.cs' = 'tests\spikes\iddcx-x64-signing'
}
if ($X64FirstPartyE1) { $inputNames += @($x64Sources.Keys) + @('backstage-driver-setup-local.exe') }
if ($X64Q35ProofSha256) {
    $inputNames += 'q35-console-proof.json'
    if ($PinnedInputs['q35-console-proof.json'] -ine $X64Q35ProofSha256) {
        throw 'The Q35 console proof lacks its independent pin.'
    }
}
if ($FirstPartyE1Doctor) {
    $inputNames += @($doctorPins.Keys)
    foreach ($name in $doctorPins.Keys) {
        if ($PinnedInputs[$name] -ine $doctorPins[$name]) { throw "Unexpected doctor binary pin: $name." }
    }
}
if ($E8PreShow) { $inputNames += @('e8-launch.exe', 'e8-fixture.exe', 'backstage_fixture_hook.dll') }
if ($PinnedInputs.Count -ne $inputNames.Count) { throw 'Expected the complete authenticated input set.' }
foreach ($name in $inputNames) {
    $path = Join-Path $TrustedBundle $name
    Assert-TrustedFile $path
    $security = Get-Acl -LiteralPath $path
    $owner = $security.GetOwner([Security.Principal.SecurityIdentifier]).Value
    if ($owner -ne 'S-1-5-32-544' -or -not $security.AreAccessRulesProtected -or
        $PinnedInputs[$name] -notmatch '^[0-9a-f]{64}$' -or
        (Get-FileHash -LiteralPath $path).Hash -ine $PinnedInputs[$name]) {
        throw "Protected input failed verification: $name."
    }
}
$mac = $ExpectedMacAddress -replace '[:-]'
$machineGuid = $ExpectedMachineGuid.ToString('D')
if ($ExpectedMachineGuid -eq [guid]::Empty -or $mac -eq '000000000000' -or
    $env:COMPUTERNAME -ine $ExpectedComputerName -or
    [guid](Get-ItemPropertyValue -Path 'HKLM:\SOFTWARE\Microsoft\Cryptography' -Name MachineGuid) -ne $ExpectedMachineGuid) {
    throw 'The host does not match the pinned disposable guest.'
}
$nics = @(Get-CimInstance Win32_NetworkAdapter | Where-Object {
    $_.MACAddress -and ($_.MACAddress -replace '[:-]') -ieq $mac
})
$computer = Get-CimInstance Win32_ComputerSystem
$os = Get-CimInstance Win32_OperatingSystem
$knownModel = $computer.Model -match 'QEMU|UTM|Virtual Machine' -or
    ($X64FirstPartyE1 -and $computer.Manufacturer -ceq 'QEMU' -and
        $computer.Model -ceq 'Standard PC (Q35 + ICH9, 2009)')
if ($nics.Count -ne 1 -or $computer.Manufacturer -notmatch 'QEMU|UTM|Apple' -or
    -not $knownModel -or $os.ProductType -ne 1 -or [int]$os.BuildNumber -lt 26100) {
    throw 'Expected the pinned QEMU/UTM Windows 11 guest, build 26100 or newer.'
}
$nativeSource = Join-Path $TrustedBundle 'IddSample.Native.cs'
Add-Type -AssemblyName WindowsBase, PresentationCore, System.Xaml
$nativeReferences = @('System.dll', 'System.Drawing.dll', 'System.Windows.Forms.dll',
    [System.Windows.Int32Rect].Assembly.Location, [System.Windows.Media.Imaging.WmpBitmapDecoder].Assembly.Location,
    [System.Xaml.XamlReader].Assembly.Location)
Add-Type -Path $nativeSource -ReferencedAssemblies $nativeReferences
function Read-BootPolicy {
    [ordered]@{
        secureBoot = Confirm-SecureBootUEFI
        codeIntegrityOptions = [BackstageE0.Native]::CodeIntegrityOptions()
    }
}
$bootPolicy = Read-BootPolicy
$testSigning = ($bootPolicy.codeIntegrityOptions -band 2) -ne 0
if ($X64FirstPartyE1) {
    if (-not [BackstageE0.Native]::IsNativeX64() -or $bootPolicy.secureBoot -ne $true -or $testSigning -or
        (Get-Process -Id $PID).SessionId -eq 0 -or
        (Get-Process -Id $PID).SessionId -ne [BackstageE0.Native]::WTSGetActiveConsoleSessionId() -or
        [BackstageE0.Native]::InputDesktopName() -cne 'Default') {
        throw 'Run elevated native x64 PowerShell in the unlocked active console with Secure Boot on and TESTSIGN inactive.'
    }
} elseif (-not [BackstageE0.Native]::IsNativeArm64() -or $bootPolicy.secureBoot -ne $false -or -not $testSigning) {
    throw 'Run native ARM64 Windows PowerShell with Secure Boot off and TESTSIGN enabled.'
}
if (-not $computer.UserName) { throw 'No signed-in console user.' }
$consoleSid = ([Security.Principal.NTAccount]$computer.UserName).Translate([Security.Principal.SecurityIdentifier])
$administrators = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
$system = [Security.Principal.SecurityIdentifier]::new('S-1-5-18')

function New-TrialDirectory([string]$Path, [string]$ConsoleAccess) {
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetOwner($administrators)
    $acl.SetAccessRuleProtection($true, $false)
    $inheritance = [Security.AccessControl.InheritanceFlags]'ContainerInherit,ObjectInherit'
    foreach ($sid in $administrators, $system) {
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $sid, 'FullControl', $inheritance, 'None', 'Allow'))
    }
    if ($ConsoleAccess) {
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $consoleSid, $ConsoleAccess, $inheritance, 'None', 'Allow'))
    }
    [IO.Directory]::CreateDirectory($Path, $acl) | Out-Null
}

function Assert-NativeFile([string]$Path) {
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        if ($reader.ReadUInt16() -ne 0x5a4d) { throw "Missing DOS header in $Path." }
        $reader.BaseStream.Position = 0x3c
        $reader.BaseStream.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne $machineType) {
            throw "Expected a native $platform PE file at $Path."
        }
    } finally { $reader.Dispose() }
}

function Find-PinnedKitTool([string]$Name, [string]$Hash) {
    $matches = @('arm64', 'x64', 'x86' | ForEach-Object {
        $candidate = Join-Path $kitBin "$_\$Name"
        if ((Test-Path -LiteralPath $candidate -PathType Leaf) -and
            (Get-FileHash -LiteralPath $candidate).Hash -ieq $Hash) { $candidate }
    })
    if ($matches.Count -ne 1) { throw "Need one $Name matching the host pin on the read-only EWDK." }
    $tool = Get-Item -LiteralPath $matches[0]
    if ($tool.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Pinned EWDK tool is a reparse point: $Name."
    }
    for ($ancestor = $tool.Directory; $ancestor; $ancestor = $ancestor.Parent) {
        if ($ancestor.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Pinned EWDK path traverses a reparse point: $Name."
        }
    }
    return $tool.FullName
}

function Get-BackstagePackages {
    Get-WindowsDriver -Online | Where-Object {
        $_.OriginalFileName -and (Split-Path $_.OriginalFileName -Leaf) -ieq 'BackstageDisplay.inf'
    }
}
function Get-BackstageNodes([object[]]$Devices) {
    $Devices | Where-Object {
        $_.InstanceId -like 'ROOT\BACKSTAGEDISPLAY\*' -or
        ($_.PSObject.Properties['HardwareID'] -and $_.HardwareID -contains 'Root\BackstageDisplay')
    }
}
function Save-Report {
    $pending = "$reportPath.pending"
    $report | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $pending -Encoding UTF8
    if ([IO.File]::Exists($reportPath)) { [IO.File]::Replace($pending, $reportPath, [NullString]::Value) }
    else { [IO.File]::Move($pending, $reportPath) }
}
function Set-Phase([string]$Phase) {
    $report.phase = $Phase
    Save-Report
}
function Initialize-FrameCapture {
    $report.frameCapture.configuration = 'initializing'
    Save-Report
    New-TrialDirectory $captureDirectory 'ReadAndExecute'
    $acl = Get-Acl -LiteralPath $captureDirectory
    $localService = [Security.Principal.SecurityIdentifier]::new('S-1-5-19')
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $localService, 'Modify', 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
    Set-Acl -LiteralPath $captureDirectory -AclObject $acl

    # The console may append an exact pinned trigger request. Its token cannot
    # replace the file, write the registry or write to the frame dump directory.
    Save-ProtectedBytes $frameMailbox ([byte[]]@())
    $acl = Get-Acl -LiteralPath $frameMailbox
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        $consoleSid, 'AppendData,Synchronize', 'Allow'))
    Set-Acl -LiteralPath $frameMailbox -AclObject $acl

    New-Item -Path $captureKey | Out-Null
    New-ItemProperty -LiteralPath $captureKey -Name CaptureFolder -PropertyType String -Value $captureDirectory | Out-Null
    $parameters = @{ TriggerUniqueness = 0; CaptureCount = 1; SkipFrames = 1; ScaleFactor = 100; CaptureSessionID = 0 }
    foreach ($name in $parameters.Keys) {
        New-ItemProperty -LiteralPath $captureKey -Name $name -PropertyType DWord -Value $parameters[$name] | Out-Null
    }
    New-ItemProperty -LiteralPath $graphicsKey -Name IddCxDebugCtrl -PropertyType DWord -Value 0x2200 | Out-Null
    $report.frameCapture.configuration = 'active'
    Save-Report
}

function Read-FrameRequests {
    # The ACL is append-only for the console and the directory is protected.
    # Open shared so a complete request may be read while the worker runs.
    $stream = [IO.File]::Open($frameMailbox, 'Open', 'Read', 'ReadWrite')
    try { $bytes = Read-BoundedBytes $stream 32 }
    finally { $stream.Dispose() }
    $requests = [Text.Encoding]::ASCII.GetString($bytes)
    $completed = [int]$report.frameCapture.applied.Count
    if (-not $expectedFrameRequests.StartsWith($requests, [StringComparison]::Ordinal)) {
        throw 'Unexpected first-party frame trigger request.'
    }
    $lineCount = [regex]::Matches($requests, "`n").Count
    if ($lineCount -gt ($completed + 1)) { throw 'First-party frame triggers must arrive one phase at a time.' }
    if ($lineCount -eq ($completed + 1)) {
        $trigger = $frameTriggers[$completed]
        $properties = Get-ItemProperty -LiteralPath $captureKey
        $prior = if ($completed) { $frameTriggers[$completed - 1] } else { 0 }
        if ($properties.CaptureFolder -cne $captureDirectory -or $properties.TriggerUniqueness -ne $prior -or
            $properties.CaptureCount -ne 1 -or $properties.SkipFrames -ne 1 -or
            $properties.ScaleFactor -ne 100 -or $properties.CaptureSessionID -ne 0 -or
            (Get-ItemPropertyValue -LiteralPath $graphicsKey -Name IddCxDebugCtrl) -ne 0x2200) {
            throw 'The first-party frame capture settings changed before the trigger.'
        }
        Set-ItemProperty -LiteralPath $captureKey -Name TriggerUniqueness -Value $trigger
        $report.frameCapture.applied += $trigger
        Save-Report
    }
}

function Remove-FrameCapture {
    if (Test-Path -LiteralPath $captureKey) {
        $owner = (Get-Item -LiteralPath $captureKey).GetValue('CaptureFolder')
        # Initialization can fail before the key records ownership. Retain
        # an unowned or replaced key for review in the protected recovery log.
        if ($owner -cne $captureDirectory) { throw 'Frame capture settings do not identify this run.' }
        $debug = (Get-Item -LiteralPath $graphicsKey).GetValue('IddCxDebugCtrl')
        if ($null -ne $debug) {
            if ($debug -ne 0x2200) { throw 'IddCx debug settings changed during the run.' }
            Remove-ItemProperty -LiteralPath $graphicsKey -Name IddCxDebugCtrl
        }
        Remove-Item -LiteralPath $captureKey
    } elseif ($report.frameCapture.configuration -eq 'active') {
        throw 'The owned frame capture settings disappeared during the run.'
    }
    if ((Test-Path -LiteralPath $captureKey) -or
        (Get-Item -LiteralPath $graphicsKey).GetValueNames() -contains 'IddCxDebugCtrl') {
        throw 'IddCx debug settings remain after cleanup.'
    }
    $report.frameCapture.configuration = 'removed'
}

function Remove-FrameDumps {
    if (-not (Test-Path -LiteralPath $captureDirectory)) {
        $report.frameCapture.dumpsRemoved = $true
        return
    }
    $folder = Get-Item -LiteralPath $captureDirectory
    $owner = (Get-Acl -LiteralPath $captureDirectory).GetOwner([Security.Principal.SecurityIdentifier])
    if (-not $folder.PSIsContainer -or ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $owner.Value -ne $administrators.Value) { throw 'Frame dump directory ownership changed.' }
    $files = @(Get-ChildItem -LiteralPath $captureDirectory -Force)
    foreach ($file in $files) {
        if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'Unexpected entry in the trial frame dump directory.'
        }
    }
    foreach ($file in $files) { Remove-Item -LiteralPath $file.FullName -Force }
    [IO.Directory]::Delete($captureDirectory, $false)
    $report.frameCapture.dumpsRemoved = $true
}

function Save-ConsoleConfig {
    $pending = "$config.pending"
    $topology = if ($report.console.Contains('Baseline')) { $report.console.Baseline.topology }
    $exerciseMode = if ($E8PreShow.IsPresent) { 'e8-pre-show' }
        elseif ($ScaleSettingsSeconds -gt 0) { 'e2-scale-settings' }
        elseif ($FirstPartyE1Doctor.IsPresent) { 'e1-firstparty-doctor' }
        elseif ($X64Q35LeaseOnly.IsPresent) { 'e1-q35-default-lease' }
        elseif ($FirstPartyE1.IsPresent) { 'e1-firstparty' }
        elseif ($null -ne $E3CursorPin) { 'e3-cursor' }
        elseif ($null -ne $E3FocusPin) { 'e3-focus' }
        else { 'e2' }
    $payload = [ordered]@{
        output = $consoleOutput; consoleSid = $consoleSid.Value
        computer = $ExpectedComputerName; machineGuid = $machineGuid; mac = $mac
        inputs = $PinnedInputs; archiveSha256 = $ArchiveSha256
        signedDllSha256 = $report.signedDllSha256; catalogSha256 = $report.catalogSha256
        signedPackage = $consolePackage
        baselineTopology = $topology; exerciseMode = $exerciseMode; platform = $platform
        q35Proof = $useQ35Proof
        frameCaptureDirectory = $captureDirectory; frameTriggers = $frameTriggers; frameMailbox = $frameMailbox
    }
    if ($exerciseMode -ceq 'e3-cursor') {
        $e3Cursor = @{
            stage = $E3CursorPin.stage; python = $E3CursorPin.python; config = $e3Config
            archiveSha256 = $E3CursorPin.archiveSha256; calibrationMode = $E3CursorPin.calibrationMode
        }
        if ($E3CursorPin.ContainsKey('pilot')) {
            $e3Cursor.repeatMode = $E3CursorPin.pilot.repeatMode
            $e3Cursor.operatorNonce = $E3CursorPin.pilot.operatorNonce
            $e3Cursor.windowsBuild = $E3CursorPin.pilot.windowsBuild
        }
        $payload.e3Cursor = $e3Cursor
    }
    if ($exerciseMode -ceq 'e2-scale-settings') { $payload.scaleSettingsSeconds = $ScaleSettingsSeconds }
    if ($exerciseMode -ceq 'e3-focus') {
        $payload.e3Focus = @{
            stage = $E3FocusPin.stage; python = $E3FocusPin.python; config = $e3FocusConfig
            archiveSha256 = $E3FocusPin.archiveSha256; trials = $E3FocusPin.trials
        }
    }
    $payload | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $pending -Encoding UTF8
    if ([IO.File]::Exists($config)) { [IO.File]::Replace($pending, $config, [NullString]::Value) }
    else { [IO.File]::Move($pending, $config) }
}
function Save-E3FocusConfig {
    $interfaceGuid = '75af3b33-656e-4d8b-b70a-2b58b93ebb38'
    $focusInputs = @{}
    foreach ($name in $E3FocusPin.inputs.Keys) {
        $digest = $E3FocusPin.inputs[$name]
        if ($digest -isnot [string] -or $digest -cnotmatch '\A[0-9a-fA-F]{64}\z') {
            throw "Invalid E3 focus input SHA-256: $name."
        }
        $focusInputs[$name] = $digest.ToLowerInvariant()
    }
    [ordered]@{
        output = (Join-Path $consoleOutput 'E3Focus')
        computer = $ExpectedComputerName; machineGuid = $machineGuid; mac = $mac
        devicePath = '\\?\ROOT#BACKSTAGEDISPLAY#0000#{' + $interfaceGuid + '}'
        instanceId = $instance; interfaceGuid = $interfaceGuid
        inputs = $focusInputs; focusTrials = $E3FocusPin.trials
    } | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $e3FocusConfig -Encoding ASCII
    Assert-TrustedFile $e3FocusConfig
}
function Save-E3CursorConfig {
    $movement = foreach ($index in 0, 1) {
        @{ type = 'rel'; data = @{ axis = @('x', 'y')[$index]; value = $E3CursorPin.crossDelta[$index] } }
    }
    $reverse = foreach ($event in $movement) {
        @{ type = 'rel'; data = @{ axis = $event.data.axis; value = -$event.data.value } }
    }
    $interfaceGuid = '75af3b33-656e-4d8b-b70a-2b58b93ebb38'
    $primary = $E3CursorPin.primaryBounds
    $slot = $E3CursorPin.slotBounds
    $phaseConfig = [ordered]@{
        output = (Join-Path $consoleOutput 'E3Cursor')
        computer = $ExpectedComputerName; machineGuid = $machineGuid; mac = $mac
        devicePath = '\\?\ROOT#BACKSTAGEDISPLAY#0000#{' + $interfaceGuid + '}'
        instanceId = $instance; interfaceGuid = $interfaceGuid
        inputs = $E3CursorPin.inputs; vmUuid = $E3CursorPin.vmUuid; qemuName = $E3CursorPin.qemuName
        launcherPid = $E3CursorPin.launcherPid; sealKey = $E3CursorPin.sealKey
        crossMove = @($movement); returnMove = @($reverse)
        focusOrigin = $E3CursorPin.focusOrigin
        focusPrimaryBounds = @{ x = $primary[0]; y = $primary[1]; width = $primary[2]; height = $primary[3] }
        focusSlotBounds = @{ x = $slot[0]; y = $slot[1]; width = $slot[2]; height = $slot[3] }
        calibrationMode = $E3CursorPin.calibrationMode
        expectedDisplacement = $E3CursorPin.expectedDisplacement
        maximumPhysicalDelta = $E3CursorPin.maximumPhysicalDelta
    }
    if ($E3CursorPin.ContainsKey('pilot')) {
        foreach ($field in @('repeatMode', 'loopbackKey', 'operatorNonce', 'loopbackPort', 'windowsBuild')) {
            $phaseConfig[$field] = $E3CursorPin.pilot[$field]
        }
        if ($phaseConfig.repeatMode -ceq 'cursor-repeat-baseline-1') {
            $phaseConfig.rawMouseDeviceSha256 = $E3CursorPin.pilot.rawMouseDeviceSha256
        }
    }
    $phaseConfig | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $e3Config -Encoding ASCII
    Assert-TrustedFile $e3Config
}
function Invoke-LoggedNative([string]$Name, [string]$Program, [string[]]$NativeArguments) {
    if ($Name -notmatch '^[a-z0-9][a-z0-9-]{0,63}$' -or -not [IO.Path]::IsPathRooted($Program) -or
        $Program -match '["\x00\r\n]' -or $NativeArguments -match '["\x00\r\n]') {
        throw 'Unexpected native program, log name or argument.'
    }
    if ($report.nativeProcessExit -eq 'unverified') { throw 'A previous native process still needs recovery.' }
    if ($report.native.Contains($Name)) { throw "Native evidence already exists for $Name." }
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $Program
    $start.WorkingDirectory = [IO.Path]::GetDirectoryName($Program)
    $start.Arguments = ($NativeArguments | ForEach-Object { '"' + ($_ -replace '(\\+)$', '$1$1') + '"' }) -join ' '
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $start
    $stdout = $stderr = $null
    $record = [ordered]@{
        phase = $report.phase; pid = $null; exitCode = $null; timedOut = $false; logsDrained = $false
    }
    $report.native[$Name] = $record
    try {
        $stdout = [IO.File]::Open((Join-Path $protected "$Name.stdout.txt"), 'CreateNew', 'Write', 'Read')
        $stderr = [IO.File]::Open((Join-Path $protected "$Name.stderr.txt"), 'CreateNew', 'Write', 'Read')
        # Journal ambiguity before launch and retain the original process
        # handle even if the executable exits before its first wait.
        $report.nativeProcessExit = 'unverified'
        Save-Report
        if (-not $process.Start()) { throw "No process handle was created for $Name." }
        if ($process.Handle -eq [IntPtr]::Zero) { throw "No process handle was retained for $Name." }
        $record.pid = $process.Id
        Save-Report
        $drains = [Threading.Tasks.Task[]]@(
            $process.StandardOutput.BaseStream.CopyToAsync($stdout)
            $process.StandardError.BaseStream.CopyToAsync($stderr)
        )
        if (-not $process.WaitForExit($TaskWaitSeconds * 1000)) {
            $record.timedOut = $true
            Save-Report
            try { $process.Kill() } catch { if (-not $process.HasExited) { throw } }
            if (-not $process.WaitForExit(10000)) { throw "$Name remains active after its deadline. Inspect the protected journal." }
        }
        $code = $process.ExitCode
        if ($code -isnot [int]) { throw "$Name has no verified exit code. Inspect the protected journal." }
        $record.exitCode = $code
        if (-not [Threading.Tasks.Task]::WaitAll($drains, 10000)) {
            throw "$Name did not close both log streams. Inspect the protected journal."
        }
        $stdout.Flush($true)
        $stderr.Flush($true)
        $record.logsDrained = $true
        $report.nativeProcessExit = 'verified'
        if ($record.timedOut) { throw "$Name exceeded its deadline. Inspect the recorded device and package state." }
        if ($code -ne 0) { throw "$Name exited with $code. See protected evidence." }
    } finally {
        try { Save-Report }
        catch { $report.nativeProcessExit = 'unverified'; throw }
        finally {
            $process.Dispose()
            if ($null -ne $stdout) { $stdout.Dispose() }
            if ($null -ne $stderr) { $stderr.Dispose() }
        }
    }
}

function Assert-StagedOwnership($Entry) {
    if ($Entry.Driver -notmatch '^oem\d+\.inf$') { throw 'Unexpected OEM INF name.' }
    $installed = Join-Path $env:windir "INF\$($Entry.Driver)"
    $storeDirectory = Split-Path $Entry.OriginalFileName
    $installedCat = Join-Path $storeDirectory 'BackstageDisplay.cat'
    $installedDll = Join-Path $storeDirectory 'BackstageDisplay.dll'
    if ((Get-FileHash -LiteralPath $installed).Hash -ine $report.infSha256 -or
        (Get-FileHash -LiteralPath $installedCat).Hash -ine $report.catalogSha256 -or
        (Get-FileHash -LiteralPath $installedDll).Hash -ine $report.signedDllSha256) {
        throw "OEM package $($Entry.Driver) differs from this trial."
    }
}

function Invoke-ConsolePhase([string]$Phase) {
    $actionArgs = "-NoLogo -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy RemoteSigned -File ""$worker"" -ConfigPath ""$config"" -Phase $Phase"
    $action = New-ScheduledTaskAction -Execute $powerShell -Argument $actionArgs
    $principal = New-ScheduledTaskPrincipal -UserId $consoleSid.Value -LogonType Interactive -RunLevel Limited
    $phaseWaitSeconds = $TaskWaitSeconds
    if ($Phase -eq 'Exercise' -and $E3CursorPin -and $E3CursorPin.ContainsKey('pilot') -and
        $E3CursorPin.pilot.repeatMode -ceq 'cursor-repeat-guarded') {
        # The experimental worker stops offers at 1550s from native readiness.
        # Bound outer setup and joins beyond its 1650s native cutoff.
        $phaseWaitSeconds = 1860
    }
    $taskSettings = @{
        Hidden = $true
        ExecutionTimeLimit = New-TimeSpan -Seconds ($phaseWaitSeconds + 15)
        AllowStartIfOnBatteries = $true
        DontStopIfGoingOnBatteries = $true
    }
    $settings = New-ScheduledTaskSettingsSet @taskSettings
    $taskName = "$taskPrefix-$Phase"
    $plannedTasks.Add($taskName)
    $report.plannedTasks = @($plannedTasks.ToArray())
    Save-Report
    Register-ScheduledTask -TaskName $taskName -Action $action -Principal $principal -Settings $settings | Out-Null
    $lastRunBeforeStart = (Get-ScheduledTaskInfo -TaskName $taskName).LastRunTime
    if ($Phase -eq 'Exercise') {
        # The scheduler can report Ready between accepting Start and running the worker.
        # Record ambiguity before the launch request, including if the request itself fails.
        $report.exerciseProcessExit = 'unverified'
        Save-Report
    }
    $elapsed = [Diagnostics.Stopwatch]::StartNew()
    Start-ScheduledTask -TaskName $taskName
    $resultPath = Join-Path $consoleOutput "$Phase.json"
    $triggerError = $null
    while ($elapsed.Elapsed.TotalSeconds -lt $phaseWaitSeconds) {
        if ($frameCaptureEnabled -and $Phase -eq 'Exercise' -and -not $triggerError) {
            try { Read-FrameRequests }
            catch { $triggerError = $_.ToString() }
        }
        if ((Test-Path -LiteralPath $resultPath -PathType Leaf) -and
            (Get-ScheduledTask -TaskName $taskName).State -eq 'Ready') {
            $taskInfo = Get-ScheduledTaskInfo -TaskName $taskName
            if ($taskInfo.LastRunTime -le $lastRunBeforeStart) {
                Start-Sleep -Milliseconds 250
                continue
            }
            $resultFile = Get-Item -LiteralPath $resultPath
            if (($resultFile.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $resultFile.Length -gt 2MB) {
                throw "Console phase $Phase wrote unexpected evidence."
            }
            $result = Get-Content -LiteralPath $resultPath -Raw | ConvertFrom-Json
            $report.console[$Phase] = $result
            $report.consoleTaskExit[$Phase] = $taskInfo.LastTaskResult
            if ($result.phase -ne $Phase -or $result.inputEvidence.archiveSha256 -ine $ArchiveSha256 -or
                $result.ok -isnot [bool] -or $result.childrenJoined -isnot [bool] -or -not $result.childrenJoined) {
                throw "Console phase $Phase did not confirm its authenticated inputs and process-tree exit."
            }
            # Only the protected worker can return these codes after publishing
            # its final result. A file in the console user's output is insufficient.
            $joinedExit = if ($result.ok) { 0x2E21 } else { 0x2E22 }
            if ($taskInfo.LastTaskResult -ne $joinedExit) {
                throw "Console phase $Phase has no matching joined exit code. Task result $($taskInfo.LastTaskResult)."
            }
            if ($E3CursorPin -and $E3CursorPin.ContainsKey('pilot') -and $result.ok) {
                $reportedBuild = $result.PSObject.Properties['windowsBuild']
                if (!$reportedBuild -or $reportedBuild.Value -cne $E3CursorPin.pilot.windowsBuild) {
                    throw "Console phase $Phase did not report the pinned Windows servicing build."
                }
            }
            if ($FirstPartyE1Doctor -and $Phase -eq 'Exercise' -and
                $result.doctorObserverExit -ne 'verified' -and ($result.ok -or $result.doctorObserverExit -ne 'not-started')) {
                Save-Report
                throw 'Doctor observer process or task cleanup could not be verified.'
            }
            if ($Phase -eq 'Exercise') {
                if ($E3CursorPin -and $E3CursorPin.ContainsKey('pilot')) {
                    $recovery = $result.PSObject.Properties['e3PilotRecoveryRequired']
                    if (!$recovery -or $recovery.Value -isnot [bool] -or $recovery.Value) {
                        Save-Report
                        throw 'E3 repeat lease or replay disposition remains unverified. Preserve the protected run.'
                    }
                }
                $report.exerciseProcessExit = 'verified'
            }
            Save-Report
            if ($triggerError) { throw "First-party frame trigger failed. $triggerError" }
            if (-not $result.ok) { throw "Console phase $Phase failed. $($result.error)" }
            if ($frameCaptureEnabled -and $Phase -eq 'Exercise' -and $report.frameCapture.applied.Count -ne 2) {
                throw 'The first-party frame run did not acknowledge both capture triggers.'
            }
            return $result
        }
        Start-Sleep -Milliseconds 250
    }
    $taskInfo = Get-ScheduledTaskInfo -TaskName $taskName
    throw "Console phase $Phase timed out. Last task result $($taskInfo.LastTaskResult)."
}

function Remove-OwnedTask([string]$Name) {
    $task = Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue
    if (-not $task) { return }
    if ($task.TaskPath -ne '\' -or @($task.Actions).Count -ne 1 -or
        $task.Actions[0].Execute -ine $powerShell -or
        -not $task.Actions[0].Arguments.Contains('"' + $config + '"')) {
        throw "Refusing to remove an unrelated scheduled task named $Name."
    }
    $couldBeActive = $task.State -ne 'Ready'
    if ($Name -eq "$taskPrefix-Exercise" -and
        ($couldBeActive -or $report.exerciseProcessExit -eq 'unverified')) {
        $report.exerciseProcessExit = 'unverified'
        Save-Report
        Stop-ScheduledTask -InputObject $task
        # A stop request is not an accounting of descendants. Retain the task record.
        return
    }
    if ($couldBeActive) { Stop-ScheduledTask -InputObject $task }
    Unregister-ScheduledTask -InputObject $task -Confirm:$false
    if (Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue) { throw "Task $Name remains registered." }
}

function Invoke-Cleanup([string]$Operation, [scriptblock]$Action) {
    if ($report.nativeProcessExit -eq 'unverified') { return }
    try { & $Action }
    catch { $report.cleanupErrors += "$Operation failed. $($_.ToString())" }
}

function Complete-TrialReport {
    $report.ok = $success -and -not $report.cleanupErrors.Count
    $captureStillOwned = $FirstPartyE1 -and $report.frameCapture.configuration -ne 'not-started' -and
        ($report.frameCapture.configuration -ne 'removed' -or -not $report.frameCapture.dumpsRemoved)
    $x64InstallStillOwned = $X64FirstPartyE1 -and $report.x64Installer.ownsState -and
        -not $report.x64Installer.cleanupVerified
    $report.phase = if ($report.cleanupErrors.Count -or $report.exerciseProcessExit -eq 'unverified' -or
        $report.nativeProcessExit -eq 'unverified' -or $captureStillOwned -or $x64InstallStillOwned) {
        'recovery-required'
    } else { 'complete' }
}

function Test-E1BaselineDisplay([object[]]$Paths, [bool]$AllowQ35Vga) {
    if ($Paths.Count -ne 1) { return $false }
    $path = $Paths[0]
    if (($path.mode.pathFlags -band 1) -eq 0 -or $path.mode.targetAvailable -ne $true) { return $false }

    # CCD reports the internal connector as the signed form of 0x80000000.
    $directTechnologies = @(0..6) + @(8..14) + @(18, [int]::MinValue)
    if ($path.mode.outputTechnology -in $directTechnologies) { return $true }
    if (-not $AllowQ35Vga -or $path.mode.outputTechnology -ne -1 -or
        $path.adapter_instance -notmatch '^PCI\\VEN_1234&DEV_1111&SUBSYS_11001AF4&REV_02\\[0-9a-f&]+$' -or
        $path.monitor_path -notmatch '^\\\\\?\\DISPLAY#Default_Monitor#[a-z0-9&]+#\{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7\}$' -or
        $path.source[0] -ne $path.target[0]) { return $false }

    # QEMU's original emulated VGA can report OTHER via the inbox BasicDisplay
    # miniport. Verify the exact live PCI binding independently of CCD.
    $device = @(Get-PnpDevice -InstanceId $path.adapter_instance -PresentOnly)
    if ($device.Count -ne 1 -or $device[0].InstanceId -ine $path.adapter_instance -or
        $device[0].Class -ine 'Display' -or $device[0].Status -ine 'OK') { return $false }
    $inf = Get-PnpDeviceProperty -InstanceId $path.adapter_instance -KeyName 'DEVPKEY_Device_DriverInfPath'
    $service = Get-PnpDeviceProperty -InstanceId $path.adapter_instance -KeyName 'DEVPKEY_Device_Service'
    return ($inf.Data -ieq 'display.inf' -and $service.Data -ieq 'BasicDisplay')
}

function Assert-E1Q35Proof($Path, $Proof) {
    if ($Proof.adapterInstance -ine $Path.adapter_instance -or
        $Proof.monitorPath -ine $Path.monitor_path -or
        $Proof.targetId -ne $Path.target[1] -or $Proof.gdiName -notmatch '^\\\\\.\\DISPLAY[1-9][0-9]*$' -or
        $Proof.pathOutputTechnology -ne -1 -or $Proof.nameOutputTechnology -ne -1 -or
        $Proof.driverInf -ine 'display.inf') {
        throw 'The independent Q35 console proof differs from the exact baseline target.'
    }
}

function Invoke-X64FrameInstall([string]$Mode) {
    $arguments = @{
        Mode = $Mode; MachineDirectory = $report.x64Installer.machineDirectory
        OperationId = [guid]$runId; Bridge = $x64Bridge
        BridgeSha256 = $PinnedInputs['backstage-driver-setup-local.exe']
    }
    if ($Mode -eq 'Install') {
        $arguments.PackageDirectory = $TrustedBundle
        $arguments.InfSha256 = $expectedInfSha256
        $arguments.DllSha256 = $expectedDllSha256
        $arguments.SignTool = $signTool
        $arguments.Inf2Cat = $inf2Cat
        $arguments.SignToolSha256 = $ExpectedSignToolSha256
        $arguments.Inf2CatSha256 = $ExpectedInf2CatSha256
    }
    $status = @(& $x64Installer @arguments)
    if ($status.Count -ne 1 -or $status[0] -cne 'complete') {
        throw "The x64 installer $Mode did not complete. Inspect its protected signing journal."
    }
}

function New-X64InstallerLayout {
    $layout = Join-Path $protected 'x64-kit'
    foreach ($name in $x64Sources.Keys) {
        $directory = Join-Path $layout $x64Sources[$name]
        [void][IO.Directory]::CreateDirectory($directory)
        $file = Join-Path $directory $name
        [IO.File]::Copy((Join-Path $TrustedBundle $name), $file)
        if ((Get-FileHash -LiteralPath $file).Hash -ine $PinnedInputs[$name]) {
            throw "The protected x64 installer input changed: $name."
        }
    }
    $stateDirectory = $report.x64Installer.machineDirectory
    if (Test-Path -LiteralPath $stateDirectory) { throw 'The x64 installer state directory already exists.' }
    New-TrialDirectory $stateDirectory ''
    $report.x64Installer.ownsState = $true
    Save-Report
}

function Read-X64SigningJournal {
    $journal = $report.x64Installer.signingJournal
    if (-not (Test-Path -LiteralPath $journal -PathType Leaf)) { return }
    $state = Get-Content -LiteralPath $journal -Raw | ConvertFrom-Json
    if ($state.operation -cne $runId -or $state.bridgeSha256 -ine $PinnedInputs['backstage-driver-setup-local.exe'] -or
        $state.infSha256 -ine $expectedInfSha256 -or
        ($state.publishedInf -and $state.publishedInf -notmatch '^oem[0-9]+\.inf$')) {
        throw 'The x64 installer journal does not identify this trial.'
    }
    return $state
}

function Remove-X64FrameInstall {
    if (-not $report.x64Installer.ownsState) { return }
    $state = Read-X64SigningJournal
    if ($state) {
        $report.x64Installer.phase = $state.phase
        Save-Report
        if ($state.phase -in 'installed','removing','removed') { Invoke-X64FrameInstall 'Remove' }
        elseif ($state.phase -in 'signing','staging','device','rolled-back') { Invoke-X64FrameInstall 'Rollback' }
        else { throw "The x64 installer requires recovery in phase $($state.phase)." }
        $state = Read-X64SigningJournal
        $report.x64Installer.phase = $state.phase
        if ($state.phase -notin 'removed','rolled-back' -or $state.publishedInf -or @($state.trustedStores).Count) {
            throw 'The x64 signing journal still records owned driver or trust resources.'
        }
        if ($state.thumbprint) {
            foreach ($store in 'CurrentUser\My', 'LocalMachine\Root', 'LocalMachine\TrustedPublisher') {
                if (Test-Path -LiteralPath "Cert:\$store\$($state.thumbprint)") {
                    throw "The trial signer remains in $store."
                }
            }
        }
    }
    if (@(Get-BackstageNodes @(Get-PnpDevice)).Count -or @(Get-BackstagePackages).Count) {
        throw 'A Backstage devnode or package remains after x64 cleanup.'
    }
    $report.x64Installer.cleanupVerified = $true
}

function Invoke-ProtectedTeardown([scriptblock]$Action) {
    if ($report.exerciseProcessExit -eq 'unverified') {
        $report.cleanupErrors += 'Console exercise processes may still be active. The task, devnode, package and test certificate were retained. Verify process-tree exit before recovery.'
        return
    }
    if ($report.nativeProcessExit -eq 'unverified') {
        $report.cleanupErrors += 'A native operation has no verified exit and log completion. The devnode, package and test certificate were retained. Inspect the protected evidence before recovery.'
        return
    }
    & $Action
}

$sourceInf = Join-Path $TrustedBundle 'BackstageDisplay.inf'
$sourceDll = Join-Path $TrustedBundle 'BackstageDisplay.dll'
$nodeProbe = Join-Path $TrustedBundle 'backstage-display-probe.exe'
$contract = Join-Path $TrustedBundle 'control-contract.exe'
foreach ($path in $sourceDll, $nodeProbe, $contract) { Assert-NativeFile $path }
if ($X64FirstPartyE1) {
    $x64Bridge = Join-Path $TrustedBundle 'backstage-driver-setup-local.exe'
    Assert-NativeFile $x64Bridge
}
if ($E8PreShow) {
    foreach ($name in 'e8-launch.exe', 'e8-fixture.exe', 'backstage_fixture_hook.dll') {
        Assert-NativeFile (Join-Path $TrustedBundle $name)
    }
}
if ($FirstPartyE1Doctor) {
    foreach ($name in $doctorPins.Keys) { Assert-NativeFile (Join-Path $TrustedBundle $name) }
}
$expectedInfSha256 = $PinnedInputs['BackstageDisplay.inf']
$expectedDllSha256 = $PinnedInputs['BackstageDisplay.dll']
if ((Get-AuthenticodeSignature -LiteralPath $sourceDll).Status -ne 'NotSigned') {
    throw "Expected the pinned unsigned Backstage INF and $platform DLL."
}
$resolvedKit = (Resolve-Path -LiteralPath $KitRoot).ProviderPath
if ($resolvedKit -notmatch '^([A-Z]:)\\') { throw 'Expected a local EWDK tool path.' }
if ($X64ToolManifestSha256) {
    Assert-PinnedRuntime $resolvedKit $X64ToolManifestSha256 @('x64/SignTool.exe', 'x86/Inf2Cat.exe')
    $kitBin = $resolvedKit
} else {
    $kitDrive = $Matches[1]
    $disk = @(Get-CimInstance Win32_LogicalDisk -Filter "DeviceID='$kitDrive'")
    if ($disk.Count -ne 1 -or $disk[0].DriveType -ne 5) { throw 'The EWDK must be on mounted read-only media.' }
    $kitBin = Join-Path $resolvedKit "bin\$KitVersion"
}
$signTool = Find-PinnedKitTool 'signtool.exe' $ExpectedSignToolSha256
$inf2Cat = Find-PinnedKitTool 'Inf2Cat.exe' $ExpectedInf2CatSha256

if ($run -match '["\r\n]' -or (Test-Path -LiteralPath $run)) {
    throw 'Set RunDirectory to a new local evidence directory.'
}
$parentDirectory = Get-Item -LiteralPath (Split-Path $run)
if (-not $parentDirectory.PSIsContainer -or $parentDirectory.PSDrive.Name -ne $env:SystemDrive.TrimEnd(':')) {
    throw 'The evidence parent must exist on the system drive.'
}
for ($ancestor = $parentDirectory; $ancestor; $ancestor = $ancestor.Parent) {
    if ($ancestor.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Evidence paths cannot traverse reparse points.' }
}

$runId = [guid]::NewGuid().ToString('N')
$taskPrefix = if ($X64FirstPartyE1) { "Backstage x64 E1 $runId" } else { "Backstage ARM E2 $runId" }
$plannedTasks = [Collections.Generic.List[string]]::new()
$protected = Join-Path $run 'protected'
$consoleOutput = Join-Path $run 'console'
$inputs = Join-Path $run 'inputs'
$consolePackage = Join-Path $inputs 'signed-package'
$worker = Join-Path $TrustedBundle 'Run-ArmE2Console.ps1'
$config = Join-Path $inputs 'config.json'
$captureDirectory = Join-Path $inputs 'iddcx-frame-capture'
$frameMailbox = Join-Path $inputs 'frame-triggers.txt'
$graphicsKey = 'HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers'
$captureKey = Join-Path $graphicsKey 'IddCxFrameCapture'
$frameTriggers = @()
$expectedFrameRequests = ''
$useQ35Proof = $false
$captureMutex = $null
$ownsCaptureMutex = $false
if ($frameCaptureEnabled) {
    $firstTrigger = [int](1 + ([BitConverter]::ToUInt32([guid]::NewGuid().ToByteArray(), 0) % 2147483646))
    $frameTriggers = @($firstTrigger, ($firstTrigger + 1))
    $expectedFrameRequests = "$($frameTriggers[0])`n$($frameTriggers[1])`n"
}
$e3Config = Join-Path $inputs 'e3-cursor.json'
$e3FocusConfig = Join-Path $inputs 'e3-focus.json'
$nodeMarker = Join-Path $protected 'ws2-root-ownership.txt'
$nodePending = Join-Path $protected 'ws2-root-registration-pending.txt'
$instance = 'ROOT\BACKSTAGEDISPLAY\0000'
$powerShell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$pnputil = Join-Path $env:SystemRoot 'System32\pnputil.exe'
$reportPath = Join-Path $protected 'result.json'
$trialName = if ($X64Q35LeaseOnly) { 'e1-q35-default-lease' }
    elseif ($E8PreShow) { 'e8-pre-show' }
    elseif ($ScaleSettingsSeconds -gt 0) { 'e2-scale-settings' }
    elseif ($FirstPartyE1Doctor) { 'e1-firstparty-doctor' }
    elseif ($FirstPartyE1) { 'e1-firstparty' }
    else { 'e2' }
$report = [ordered]@{
    ok = $false; phase = 'preflight'; runId = $runId; platform = $platform; kitVersion = $KitVersion; bootPolicy = $bootPolicy
    trial = $trialName
    archiveSha256 = $ArchiveSha256; inputs = $PinnedInputs
    signToolSha256 = $ExpectedSignToolSha256; inf2CatSha256 = $ExpectedInf2CatSha256
    infSha256 = $expectedInfSha256; unsignedDllSha256 = $expectedDllSha256; catalogSha256 = $null
    signedDllSha256 = $null; certificate = $null; publishedInf = $null; instance = $instance
    plannedTasks = @(); console = [ordered]@{}; consoleTaskExit = [ordered]@{}
    baselinePnp = @(); restoredPnp = @()
    error = $null; cleanupErrors = @(); exerciseProcessExit = 'not-started'
    native = [ordered]@{}; nativeProcessExit = 'not-started'
}
if ($ScaleSettingsSeconds -gt 0) { $report.scaleSettingsSeconds = $ScaleSettingsSeconds }
if ($X64FirstPartyE1) {
    $stateDirectory = "$run.x64-state-$runId"
    $report.x64Installer = [ordered]@{
        machineDirectory = $stateDirectory
        signingJournal = Join-Path $stateDirectory "driver-$runId\signing.json"
        ownsState = $false; phase = 'not-started'; cleanupVerified = $false
        toolManifestSha256 = $X64ToolManifestSha256; q35ProofSha256 = $X64Q35ProofSha256
    }
    $x64Installer = Join-Path $protected 'x64-kit\driver\Install-BackstageDisplayX64.ps1'
}
if ($FirstPartyE1) {
    $report.frameCapture = [ordered]@{
        configuration = 'not-started'; directory = $captureDirectory
        triggers = $frameTriggers; applied = @(); dumpsRemoved = $false
    }
} elseif ($E3CursorPin -or $E3FocusPin) {
    $e3 = if ($E3FocusPin) { $E3FocusPin } else { $E3CursorPin }
    $longFocus = $E3FocusPin -and $E3FocusPin.trials -eq 10000
    if (($longFocus -and $TaskWaitSeconds -ne 1200) -or
        (!$longFocus -and ($TaskWaitSeconds -lt 125 -or $TaskWaitSeconds -gt 180))) {
        throw 'The protected E3 exercise cutoff does not match its trial count.'
    }
    Assert-TrustedDirectory ([IO.DirectoryInfo]::new($e3.stage)) $false
    Assert-NativeFile $e3.python
    foreach ($name in $e3.inputs.Keys) {
        $file = Join-Path $e3.stage $name
        Assert-TrustedFile $file
        if ($name.EndsWith('.exe')) { Assert-NativeFile $file }
        if ((Get-FileHash -LiteralPath $file).Hash -ine $e3.inputs[$name]) {
            throw "Protected E3 input failed verification: $name."
        }
    }
    $report.exercise = if ($E3FocusPin) { 'E3Focus' } elseif ($E3CursorPin.calibrationMode) {
        'E3Calibration'
    } else { 'E3Cursor' }
    $report.e3ArchiveSha256 = $e3.archiveSha256
    if ($E3CursorPin -and $E3CursorPin.ContainsKey('pilot')) {
        $ubr = Get-ItemPropertyValue -Path 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -Name UBR
        if ("$($os.BuildNumber).$ubr" -cne $E3CursorPin.pilot.windowsBuild) {
            throw 'Elevated E3 preflight did not observe the pinned Windows servicing build.'
        }
        $report.exercise = 'E3Cursor'
        $report.windowsBuild = "$($os.BuildNumber).$ubr"
        $report.e3PilotMode = $E3CursorPin.pilot.repeatMode
        $report.e3PilotOperatorNonce = $E3CursorPin.pilot.operatorNonce
    }
}
$stageAttempted = $false
$success = $false
$storePaths = 'LocalMachine\My', 'LocalMachine\Root', 'LocalMachine\TrustedPublisher'
$mutexName = if ($X64FirstPartyE1) { 'Global\Backstage-E1-X64' } else { 'Global\Backstage-E2-Arm64' }
$mutex = [Threading.Mutex]::new($false, $mutexName)
try { $ownsMutex = $mutex.WaitOne(0) }
catch [Threading.AbandonedMutexException] { $ownsMutex = $true }
if (-not $ownsMutex) { $mutex.Dispose(); throw 'A native display trial is already running.' }

try {
    if ($FirstPartyE1) {
        $captureMutex = [Threading.Mutex]::new($false, 'Global\Backstage-E0-IddCx-Sample')
        try { $ownsCaptureMutex = $captureMutex.WaitOne(0) }
        catch [Threading.AbandonedMutexException] { $ownsCaptureMutex = $true }
        if (-not $ownsCaptureMutex) { throw 'Another IddCx diagnostic capture is running.' }
        if ((Test-Path -LiteralPath $captureKey) -or
            (Get-Item -LiteralPath $graphicsKey).GetValueNames() -contains 'IddCxDebugCtrl') {
            throw 'The guest already has IddCx frame capture or debug settings.'
        }
    }
    $deviceInventory = @(Get-PnpDevice)
    if (@(Get-BackstageNodes $deviceInventory).Count -or @(Get-BackstagePackages).Count) {
        throw 'A Backstage devnode or staged package already exists.'
    }
    if (Test-Path -LiteralPath $run) { throw 'The evidence directory already exists.' }
    New-TrialDirectory $run 'ReadAndExecute'
    New-TrialDirectory $protected ''
    New-TrialDirectory $inputs 'ReadAndExecute'
    New-TrialDirectory $consoleOutput 'Modify'
    $report.baselinePnp = @(Get-PnpDevice -PresentOnly | Sort-Object InstanceId |
        Select-Object InstanceId, Status)
    Save-Report
    Save-ConsoleConfig
    $baseline = Invoke-ConsolePhase 'Baseline'
    if ($FirstPartyE1) {
        $allowQ35Vga = $X64FirstPartyE1 -and $computer.Manufacturer -ceq 'QEMU' -and
            $computer.Model -ceq 'Standard PC (Q35 + ICH9, 2009)'
        if (-not (Test-E1BaselineDisplay @($baseline.topology.active.paths) $allowQ35Vga)) {
            throw 'First-party E1 requires one active direct guest display before the test device starts.'
        }
        $baselinePath = $baseline.topology.active.paths[0]
        if ($baselinePath.mode.outputTechnology -eq -1) {
            if (-not $X64Q35ProofSha256) { throw 'The Q35 VGA path requires independently pinned CCD and GDI proof.' }
            $proof = Get-Content -LiteralPath (Join-Path $TrustedBundle 'q35-console-proof.json') -Raw | ConvertFrom-Json
            Assert-E1Q35Proof $baselinePath $proof
            $useQ35Proof = $true
        } elseif ($X64Q35ProofSha256) {
            throw 'The independent Q35 VGA proof is valid only for the exact OTHER baseline.'
        }
    }

    if ($X64FirstPartyE1) {
        if ($frameCaptureEnabled) {
            Set-Phase 'frame-capture-setup'
            Initialize-FrameCapture
        }
        Set-Phase 'x64-install'
        New-X64InstallerLayout
        $stageAttempted = $true
        Invoke-X64FrameInstall 'Install'
        $signingState = Read-X64SigningJournal
        if (-not $signingState -or $signingState.phase -cne 'installed' -or -not $signingState.publishedInf) {
            throw 'The x64 installer did not record the exact started package.'
        }
        $report.x64Installer.phase = $signingState.phase
        $report.publishedInf = $signingState.publishedInf
        $report.certificate = $signingState.thumbprint
        $report.signedDllSha256 = $signingState.dllSha256
        $report.catalogSha256 = $signingState.catSha256
        Save-Report
        $staged = @(Get-BackstagePackages | Where-Object Driver -eq $report.publishedInf)
        if ($staged.Count -ne 1) { throw 'Cannot locate the exact staged x64 trial package.' }
        Assert-StagedOwnership $staged[0]
        $package = Join-Path (Split-Path -Parent $report.x64Installer.signingJournal) 'package'
        New-TrialDirectory $consolePackage 'ReadAndExecute'
        foreach ($name in 'BackstageDisplay.inf', 'BackstageDisplay.dll', 'BackstageDisplay.cat') {
            Copy-Item -LiteralPath (Join-Path $package $name) -Destination $consolePackage
        }
    } else {
        Set-Phase 'sign'
        $signing = Join-Path $protected 'package'
        New-TrialDirectory $signing ''
        $inf = Join-Path $signing 'BackstageDisplay.inf'
        $dll = Join-Path $signing 'BackstageDisplay.dll'
        $cat = Join-Path $signing 'BackstageDisplay.cat'
        Copy-Item -LiteralPath $sourceInf, $sourceDll -Destination $signing
        if ((Get-FileHash -LiteralPath $inf).Hash -ine $ExpectedInfSha256 -or
            (Get-FileHash -LiteralPath $dll).Hash -ine $ExpectedDllSha256) { throw 'Copied package changed.' }
        $certParams = @{
            Type = 'CodeSigningCert'; Subject = "CN=Backstage ARM E2 $runId"
            CertStoreLocation = 'Cert:\LocalMachine\My'; KeyExportPolicy = 'NonExportable'
            HashAlgorithm = 'SHA256'; NotAfter = (Get-Date).AddDays(2)
        }
        $cert = New-SelfSignedCertificate @certParams
        $report.certificate = $cert.Thumbprint
        Save-Report
        Invoke-LoggedNative 'sign-dll' $signTool @('sign', '/fd', 'SHA256', '/sm', '/sha1', $report.certificate, $dll)
        Invoke-LoggedNative 'make-catalog' $inf2Cat @("/driver:$signing", '/os:10_GE_ARM64', '/uselocaltime')
        Invoke-LoggedNative 'sign-catalog' $signTool @('sign', '/fd', 'SHA256', '/sm', '/sha1', $report.certificate, $cat)
        $cer = Join-Path $protected 'trial-public.cer'
        Export-Certificate -Cert $cert -FilePath $cer | Out-Null
        foreach ($store in 'Root', 'TrustedPublisher') {
            Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null
        }
        Invoke-LoggedNative 'verify-catalog' $signTool @('verify', '/pa', $cat)
        Invoke-LoggedNative 'verify-inf-member' $signTool @('verify', '/pa', '/c', $cat, $inf)
        Invoke-LoggedNative 'verify-dll-member' $signTool @('verify', '/pa', '/c', $cat, $dll)
        foreach ($file in $dll, $cat) {
            $signature = Get-AuthenticodeSignature -LiteralPath $file
            if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Thumbprint -ine $report.certificate) {
                throw "Signed file $file did not verify with this trial's certificate."
            }
        }
        $keyEntry = "Cert:\LocalMachine\My\$($report.certificate)"
        Remove-Item -LiteralPath $keyEntry -DeleteKey
        if (Test-Path -LiteralPath $keyEntry) { throw 'The trial signing key still exists.' }
        $report.catalogSha256 = (Get-FileHash -LiteralPath $cat).Hash
        $report.signedDllSha256 = (Get-FileHash -LiteralPath $dll).Hash
        Set-Phase 'stage'
        $stageAttempted = $true
        $report.publishedInf = [BackstageE0.Native]::StagePackage($inf)
        Save-Report
        $staged = @(Get-BackstagePackages | Where-Object Driver -eq $report.publishedInf)
        if ($staged.Count -ne 1) { throw 'Cannot locate the exact staged trial package.' }
        Assert-StagedOwnership $staged[0]
        New-TrialDirectory $consolePackage 'ReadAndExecute'
        Copy-Item -LiteralPath $inf, $dll, $cat -Destination $consolePackage

        if ($FirstPartyE1) {
            Set-Phase 'frame-capture-setup'
            Initialize-FrameCapture
        }
        Set-Phase 'node-create'
        $pins = @($ExpectedComputerName, $machineGuid, $mac, $protected, $report.publishedInf)
        Invoke-LoggedNative 'node-create' $nodeProbe (@('node-create') + $pins)
    }
    $binding = Get-PnpDeviceProperty -InstanceId $instance -KeyName DEVPKEY_Device_DriverInfPath
    $problem = Get-PnpDeviceProperty -InstanceId $instance -KeyName DEVPKEY_Device_ProblemCode
    $report.binding = [ordered]@{ inf = $binding.Data; problem = $problem.Data }
    if ($binding.Data -ine $report.publishedInf -or $problem.Data -ne 0) {
        throw 'The exact trial node did not start with the staged trial package.'
    }

    Set-Phase 'exercise'
    if ($E3CursorPin) { Save-E3CursorConfig }
    if ($E3FocusPin) { Save-E3FocusConfig }
    Save-ConsoleConfig
    $null = Invoke-ConsolePhase 'Exercise'
    $success = $true
} catch {
    $report.error = $_.ToString()
} finally {
    if (Test-Path -LiteralPath $reportPath) {
        Invoke-Cleanup 'Journal cleanup' { Set-Phase 'cleanup' }
        foreach ($name in $plannedTasks.ToArray()) {
            Invoke-Cleanup "Remove scheduled task $name" { Remove-OwnedTask $name }
        }
        Invoke-ProtectedTeardown {
            if ($X64FirstPartyE1) {
                Invoke-Cleanup 'Remove owned x64 install' { Remove-X64FrameInstall }
            }
            $registrationRecords = @($nodeMarker, $nodePending)
            if (-not $X64FirstPartyE1 -and (Test-Path -LiteralPath $registrationRecords -PathType Leaf | Where-Object { $_ })) {
                Invoke-Cleanup 'Remove owned devnode' {
                    if ($report.publishedInf -notmatch '^oem\d+\.inf$') { throw 'No pinned published INF for removal.' }
                    $pins = @($ExpectedComputerName, $machineGuid, $mac, $protected, $report.publishedInf)
                    Invoke-LoggedNative 'node-remove' $nodeProbe (@('node-remove') + $pins)
                    if (Test-Path -LiteralPath $registrationRecords | Where-Object { $_ }) {
                        throw 'A native registration record remains.'
                    }
                }
            }
            if ($FirstPartyE1 -and $report.frameCapture.configuration -ne 'not-started') {
                Invoke-Cleanup 'Remove owned IddCx diagnostics' {
                    if (@(Get-BackstageNodes @(Get-PnpDevice)).Count) { throw 'The trial devnode is still present.' }
                    Remove-FrameCapture
                }
                Invoke-Cleanup 'Remove private IddCx frame dumps' {
                    if ($report.frameCapture.configuration -ne 'removed') { throw 'Frame capture settings still require recovery.' }
                    Remove-FrameDumps
                }
            }
            if ($stageAttempted -and -not $X64FirstPartyE1) {
                Invoke-Cleanup 'Remove owned driver package' {
                    if ((Test-Path -LiteralPath $registrationRecords | Where-Object { $_ }) -or
                        @(Get-BackstageNodes @(Get-PnpDevice)).Count) {
                        throw 'A Backstage devnode or registration record remains. Inspect the protected evidence before removal.'
                    }
                    $entries = @(Get-BackstagePackages)
                    if ($entries.Count -gt 1) { throw 'More than one Backstage package is present.' }
                    if ($entries.Count -eq 1) {
                        Assert-StagedOwnership $entries[0]
                        if ($report.publishedInf -and $entries[0].Driver -ine $report.publishedInf) {
                            throw 'Staged package number changed.'
                        }
                        $report.publishedInf = $entries[0].Driver
                        Save-Report
                        Invoke-LoggedNative 'delete-package' $pnputil @('/delete-driver', $report.publishedInf)
                    }
                    if (@(Get-BackstagePackages).Count) { throw 'A Backstage package remains staged.' }
                }
            }
            if ($report.certificate -and -not $X64FirstPartyE1) {
                foreach ($store in $storePaths) {
                    Invoke-Cleanup "Remove trial certificate from $store" {
                        $entry = "Cert:\$store\$($report.certificate)"
                        if (Test-Path -LiteralPath $entry) {
                            if ($store -eq 'LocalMachine\My') { Remove-Item -LiteralPath $entry -DeleteKey }
                            else { Remove-Item -LiteralPath $entry }
                        }
                        if (Test-Path -LiteralPath $entry) { throw 'The trial certificate remains.' }
                    }
                }
            }
            if ($X64FirstPartyE1) {
                Invoke-Cleanup 'Verify stock boot policy' {
                    $report.restoredBootPolicy = Read-BootPolicy
                    if (-not $report.restoredBootPolicy.secureBoot -or
                        $report.restoredBootPolicy.codeIntegrityOptions -ne $bootPolicy.codeIntegrityOptions) {
                        throw 'The x64 boot policy differs from the preflight measurement.'
                    }
                }
            }
            if ($stageAttempted) {
                Invoke-Cleanup 'Verify PnP baseline' {
                    $deadline = [DateTime]::UtcNow.AddSeconds(20)
                    do {
                        $remaining = @(Get-BackstageNodes @(Get-PnpDevice))
                        $report.restoredPnp = @(Get-PnpDevice -PresentOnly | Sort-Object InstanceId |
                            Select-Object InstanceId, Status)
                        if (-not $remaining.Count -and
                            ($report.baselinePnp | ConvertTo-Json -Compress) -ceq ($report.restoredPnp | ConvertTo-Json -Compress)) {
                            break
                        }
                        if ([DateTime]::UtcNow -ge $deadline) { throw 'The original present PnP inventory was not restored.' }
                        Start-Sleep -Milliseconds 500
                    } while ($true)
                }
                Invoke-Cleanup 'Verify console topology baseline' {
                    $restored = Invoke-ConsolePhase 'Restored'
                    if (($baseline.topology | ConvertTo-Json -Depth 20 -Compress) -cne
                        ($restored.topology | ConvertTo-Json -Depth 20 -Compress)) {
                        throw 'The original active and saved console topologies were not restored.'
                    }
                }
                Invoke-Cleanup 'Remove the restored-state task' { Remove-OwnedTask "$taskPrefix-Restored" }
            }
        }
        Complete-TrialReport
        try { Save-Report }
        finally {
            $label = if ($FirstPartyE1) { 'E1 first-party' } else { 'E2' }
            Write-Host "$platform $label evidence: $reportPath"
        }
    }
    if ($ownsCaptureMutex) { $captureMutex.ReleaseMutex() }
    if ($captureMutex) { $captureMutex.Dispose() }
    $mutex.ReleaseMutex()
    $mutex.Dispose()
}
if (-not $report.ok) {
    throw (@($report.error) + @($report.cleanupErrors) -join [Environment]::NewLine)
}
