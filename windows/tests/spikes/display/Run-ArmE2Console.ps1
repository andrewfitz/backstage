#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ConfigPath,
    [Parameter(Mandatory)][ValidateSet('Baseline', 'Exercise', 'Restored', 'Cue')][string]$Phase
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$config = Get-Content -LiteralPath $ConfigPath -Raw | ConvertFrom-Json
if ($Phase -eq 'Cue') {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    $session = (Get-Process -Id $PID).SessionId
    if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or
        $session -eq 0 -or [Threading.Thread]::CurrentThread.GetApartmentState() -ne 'STA') {
        throw 'The frame cue requires the unelevated interactive STA worker.'
    }
    Add-Type -AssemblyName WindowsBase, PresentationCore, System.Xaml
    $nativeReferences = @('System.dll', 'System.Drawing.dll', 'System.Windows.Forms.dll',
        [System.Windows.Int32Rect].Assembly.Location, [System.Windows.Media.Imaging.WmpBitmapDecoder].Assembly.Location,
        [System.Xaml.XamlReader].Assembly.Location)
    Add-Type -Path (Join-Path $PSScriptRoot 'IddSample.Native.cs') -ReferencedAssemblies $nativeReferences
    if (-not [BackstageE0.Native]::IsNativeArm64() -or
        $session -ne [BackstageE0.Native]::WTSGetActiveConsoleSessionId()) {
        throw 'The frame cue worker is outside the active console.'
    }
    $context = [BackstageE0.Native]::SetThreadDpiAwarenessContext([IntPtr]::new(-4))
    if ($context -eq [IntPtr]::Zero) { throw 'Could not set the frame cue DPI context.' }
    $display = [Drawing.Rectangle]::new($config.x, $config.y, $config.width, $config.height)
    $window = $null
    $previous = $null
    $dumpTarget = $null
    $fingerprint = '^(?<target>S0_Ad[0-9a-f]{1,16}_T[0-9a-f]+)_Frame(?<frame>\d+)_\d+_\d+\.(?:png|jxr)$'
    function Assert-CueDisplay {
        $outputs = @([Windows.Forms.Screen]::AllScreens | Where-Object { $_.Bounds.IntersectsWith($display) })
        if ($outputs.Count -ne 1 -or $outputs[0].Primary -or $outputs[0].Bounds -ne $display -or
            $session -ne [BackstageE0.Native]::WTSGetActiveConsoleSessionId() -or
            [BackstageE0.Native]::InputDesktopName() -cne 'Default') {
            throw 'The cue bounds are outside the exact non-primary console monitor.'
        }
        if ($window -and $window.Visible -and
            $window.RectangleToScreen($window.ClientRectangle) -ne $display) {
            throw 'The cue client bounds moved away from the leased monitor.'
        }
    }
    try {
        [Console]::WriteLine('ready')
        foreach ($framePhase in 0, 1) {
            if ([Console]::ReadLine() -cne "paint $framePhase") { throw 'Unexpected cue paint command.' }
            Assert-CueDisplay
            if (-not $window) {
                $window = [BackstageE0.PatternWindow]::new($display, $config.cue, $true)
                $window.Show()
            }
            Assert-CueDisplay
            $window.PaintFrame($framePhase)
            Assert-CueDisplay
            [Console]::WriteLine('painted')
            $command = [Console]::ReadLine()
            if ($command -cnotmatch "^match $framePhase ([1-9][0-9]{0,9})$") {
                throw 'Unexpected cue matching command.'
            }
            $trigger = [uint32]$Matches[1]
            $matched = $null
            $deadline = [DateTime]::UtcNow.AddSeconds(15)
            do {
                Assert-CueDisplay
                $window.PaintFrame($framePhase)
                foreach ($file in @(Get-ChildItem -LiteralPath $config.captureDirectory -Force)) {
                    if ($file.PSIsContainer -or $file.Name -notmatch $fingerprint -or
                        $file.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
                        throw 'The private IddCx capture directory contains an unexpected file.'
                    }
                    $target = $Matches.target.ToLowerInvariant()
                    $frame = [uint64]$Matches.frame
                    if ($dumpTarget -and $target -cne $dumpTarget) {
                        throw 'IddCx produced dumps for multiple targets.'
                    }
                    $dumpTarget = $target
                    if ($matched -or ($previous -and $frame -le $previous.frameNumber)) { continue }
                    try {
                        if (-not $window.MatchesCapturedFrame($file.FullName, $framePhase, $display.Width, $display.Height)) {
                            continue
                        }
                        $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
                    } catch [System.Management.Automation.MethodInvocationException], [IO.IOException] {
                        # A newly enumerated dump may still be getting written.
                        continue
                    }
                    $matched = [ordered]@{
                        phase = $framePhase; trigger = $trigger; target = $target; frameNumber = $frame
                        filename = $file.Name; sha256 = $hash
                    }
                }
                if ($matched) { break }
                Start-Sleep -Milliseconds 85
            } while ([DateTime]::UtcNow -lt $deadline)
            if (-not $matched) { throw "No matching private IddCx frame for phase $framePhase." }
            Assert-CueDisplay
            $previous = $matched
            [Console]::WriteLine(($matched | ConvertTo-Json -Compress))
        }
        if ([Console]::ReadLine() -cne 'close') { throw 'Missing cue teardown command.' }
    } finally {
        if ($window) { $window.Dispose() }
        [void][BackstageE0.Native]::SetThreadDpiAwarenessContext($context)
        $identity.Dispose()
    }
    return
}

$out = Join-Path $config.output $Phase
$result = [ordered]@{ ok = $false; phase = $Phase; error = $null; topology = $null; childrenJoined = $true }

function Invoke-LoggedProbe([string]$Name, [string]$Program, [string[]]$ProbeArguments) {
    if ($ProbeArguments -match '["\r\n]') { throw 'Unexpected character in a probe argument.' }
    $arguments = ($ProbeArguments | ForEach-Object { '"' + ($_ -replace '(\\+)$', '$1$1') + '"' }) -join ' '
    $launch = @{
        FilePath = $Program
        WorkingDirectory = Split-Path -Parent $Program
        ArgumentList = $arguments
        NoNewWindow = $true
        Wait = $true
        PassThru = $true
        RedirectStandardOutput = Join-Path $out "$Name.stdout.txt"
        RedirectStandardError = Join-Path $out "$Name.stderr.txt"
    }
    # Windows PowerShell -Wait joins the process and all its descendants.
    $result.childrenJoined = $false
    $process = Start-Process @launch
    if (-not $process) { throw "No process completion evidence for $Name." }
    try {
        $code = $process.ExitCode
        if ($code -isnot [int]) { throw "No process exit code evidence for $Name." }
        $result.childrenJoined = $true
        if ($code -ne 0) { throw "$Name exited with $code." }
    } finally { $process.Dispose() }
}

function Assert-Complete([string]$Name) {
    $lines = @(Get-Content -LiteralPath (Join-Path $out "$Name.stdout.txt"))
    if (-not $lines.Count) { throw "$Name produced no evidence." }
    $record = $lines[-1] | ConvertFrom-Json
    if ($record.event -ne 'complete' -or $record.data.ok -ne $true) {
        throw "$Name did not report successful completion."
    }
}

function Read-ConsoleTopology([string]$Name) {
    Invoke-LoggedProbe $Name $probe (@('console-topology') + $pins)
    $records = @(Get-Content -LiteralPath (Join-Path $out "$Name.stdout.txt") | ConvertFrom-Json)
    if ($records.Count -ne 1 -or $records[0].event -ne 'console-topology' -or
        -not $records[0].data.active.paths.Count -or -not $records[0].data.saved.paths.Count) {
        throw 'Console topology evidence is incomplete.'
    }
    return $records[0].data
}

function Assert-Baseline([string]$After) {
    $observed = Read-ConsoleTopology "topology-$After"
    if (($observed | ConvertTo-Json -Depth 20 -Compress) -cne
        ($config.baselineTopology | ConvertTo-Json -Depth 20 -Compress)) {
        throw "The original active or saved topology is unverified after $After."
    }
}

function Invoke-Exercise {
    Assert-Baseline 'staging'
    Invoke-LoggedProbe 'discover' $probe (@('discover') + $pins)
    $events = @(Get-Content -LiteralPath (Join-Path $out 'discover.stdout.txt') | ConvertFrom-Json |
        Where-Object { $_.event -eq 'interface' })
    if ($events.Count -ne 1) { throw 'Discovery did not return exactly one Backstage interface.' }
    $device = $events[0].data
    $interfaceGuid = [guid]'75af3b33-656e-4d8b-b70a-2b58b93ebb38'
    $expectedPath = '\\?\ROOT#BACKSTAGEDISPLAY#0000#{' + $interfaceGuid.ToString('D') + '}'
    if ($device.instanceId -ine 'ROOT\BACKSTAGEDISPLAY\0000' -or
        [guid]$device.interfaceGuid -ne $interfaceGuid -or $device.devicePath -ine $expectedPath) {
        throw 'Discovery did not identify the exact trial devnode and control interface.'
    }
    $result.device = $device
    Invoke-LoggedProbe 'control-contract' $contract @($device.devicePath)
    Assert-Baseline 'control-contract'
    $pinnedInterface = $pins + @($device.devicePath, $device.instanceId, $device.interfaceGuid)
    if ($config.firstPartyE1) {
        $name = 'e1-firstparty'
        $privateHome = Join-Path $out 'firstparty-home'
        New-Item -Path $privateHome -ItemType Directory | Out-Null
        Invoke-LoggedProbe $name $probe (@($name) + $pinnedInterface + @(
            $privateHome, $PSCommandPath, $config.frameCaptureDirectory,
            [string]$config.frameTriggers[0], [string]$config.frameTriggers[1], $config.frameMailbox))
        Assert-Complete $name
        $records = @(Get-Content -LiteralPath (Join-Path $out "$name.stdout.txt") | ConvertFrom-Json)
        $observations = @($records | Where-Object event -eq 'e1-frames')
        $restored = @($records | Where-Object event -eq 'production-cleanup')
        if ($observations.Count -ne 1 -or $observations[0].data.source -cne 'IddCxFrameCapture' -or
            $observations[0].data.slot -ne 1 -or $observations[0].data.path.adapter_instance -ine $device.instanceId -or
            $restored.Count -ne 1 -or -not $restored[0].data.allSlotsFree -or
            -not $restored[0].data.originalTopologyRestored -or -not $restored[0].data.originalSavedTopologyRestored -or
            $restored[0].data.releaseErrors.Count) {
            throw 'First-party E1 did not verify IddCx frame origin and lease cleanup.'
        }
        $frames = @($observations[0].data.frames)
        if ($frames.Count -ne 2 -or $frames[0].target -ine $frames[1].target -or
            $frames[0].frameNumber -ge $frames[1].frameNumber -or $frames[0].sha256 -ieq $frames[1].sha256) {
            throw 'First-party E1 did not verify two distinct ordered frames from one IddCx target.'
        }
        for ($index = 0; $index -lt 2; $index++) {
            if ($frames[$index].phase -ne $index -or $frames[$index].trigger -ne $config.frameTriggers[$index] -or
                $frames[$index].sha256 -notmatch '^[0-9a-f]{64}$' -or
                $frames[$index].target -notmatch '^S0_Ad[0-9a-f]{1,16}_T[0-9a-f]+$') {
                throw 'First-party E1 frame evidence did not match the pinned trigger and IddCx dump identity.'
            }
        }
        Assert-Baseline $name
        $result.frameEvidence = $observations[0].data
        $result.frameCleanup = $restored[0].data
        return
    }
    $slot = 2
    foreach ($scale in '100', '200') {
        $name = "e2-$scale"
        Invoke-LoggedProbe $name $probe (@('e2') + $pinnedInterface + @([string]$slot, '1920', '1080', $scale))
        Assert-Complete $name
        Assert-Baseline $name
        $slot++
    }
    foreach ($scale in '100', '200') {
        $name = "production-e2-$scale"
        $privateHome = Join-Path $out "production-home-$scale"
        New-Item -Path $privateHome -ItemType Directory | Out-Null
        $slot = if ($scale -eq '100') { '1' } else { '4' }
        Invoke-LoggedProbe $name $probe (@('production-e2') + $pinnedInterface +
            @($slot, '1920', '1080', $scale, $privateHome))
        $records = @(Get-Content -LiteralPath (Join-Path $out "$name.stdout.txt") | ConvertFrom-Json)
        $restored = @($records | Where-Object { $_.event -eq 'production-cleanup' })
        if ($restored.Count -ne 1 -or -not $restored[0].data.allSlotsFree -or
            -not $restored[0].data.originalTopologyRestored -or
            -not $restored[0].data.originalSavedTopologyRestored -or $restored[0].data.releaseErrors.Count) {
            throw 'Production E2 did not verify slot and topology cleanup.'
        }
        Assert-Baseline $name
    }
}

try {
    New-Item -Path $out -ItemType Directory | Out-Null
    $probe = Join-Path $PSScriptRoot 'backstage-display-probe.exe'
    $contract = Join-Path $PSScriptRoot 'control-contract.exe'
    $pins = @($config.computer, $config.machineGuid, $config.mac)
    $verifiedInputs = [ordered]@{}
    foreach ($property in $config.inputs.PSObject.Properties) {
        $name = $property.Name
        $hash = (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot $name)).Hash
        if ($hash -ine $property.Value) { throw "Console input failed verification: $name." }
        $verifiedInputs[$name] = $hash
    }
    $result.inputEvidence = [ordered]@{
        archiveSha256 = $config.archiveSha256; unsignedFiles = $verifiedInputs
        signedFiles = [ordered]@{}
    }
    if ($Phase -eq 'Exercise') {
        $signedPins = @{
            'BackstageDisplay.inf' = $verifiedInputs['BackstageDisplay.inf']
            'BackstageDisplay.dll' = $config.signedDllSha256
            'BackstageDisplay.cat' = $config.catalogSha256
        }
        foreach ($name in $signedPins.Keys) {
            $hash = (Get-FileHash -LiteralPath (Join-Path $config.signedPackage $name)).Hash
            if ($hash -ine $signedPins[$name]) { throw "Console package failed verification: $name." }
            $result.inputEvidence.signedFiles[$name] = $hash
        }
    }
    $nativeSource = Join-Path $PSScriptRoot 'IddSample.Native.cs'
    $result.childrenJoined = $false
    Add-Type -AssemblyName WindowsBase, PresentationCore, System.Xaml
    $nativeReferences = @('System.dll', 'System.Drawing.dll', 'System.Windows.Forms.dll',
        [System.Windows.Int32Rect].Assembly.Location, [System.Windows.Media.Imaging.WmpBitmapDecoder].Assembly.Location,
        [System.Xaml.XamlReader].Assembly.Location)
    Add-Type -Path $nativeSource -ReferencedAssemblies $nativeReferences
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;

public static class ArmE2Token {
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(IntPtr token, int informationClass,
        IntPtr information, int length, out int needed);

    public static string Integrity() {
        using (var identity = WindowsIdentity.GetCurrent()) {
            int needed;
            GetTokenInformation(identity.Token, 25, IntPtr.Zero, 0, out needed);
            if (needed <= 0) throw new Win32Exception();
            IntPtr info = Marshal.AllocHGlobal(needed);
            try {
                if (!GetTokenInformation(identity.Token, 25, info, needed, out needed))
                    throw new Win32Exception();
                return new SecurityIdentifier(Marshal.ReadIntPtr(info)).Value;
            } finally { Marshal.FreeHGlobal(info); }
        }
    }
}
'@
    $result.childrenJoined = $true
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
        $integrity = [ArmE2Token]::Integrity()
        $result.session = $session
        $result.integrity = $integrity
        if ($identity.User.Value -ne $config.consoleSid -or $session -eq 0 -or
            $session -ne [BackstageE0.Native]::WTSGetActiveConsoleSessionId() -or
            $integrity -ne 'S-1-16-8192' -or
            [BackstageE0.Native]::InputDesktopName() -ne 'Default') {
            throw 'An unlocked active console with a medium-integrity user token is required.'
        }
    } finally { $identity.Dispose() }
    if (-not [BackstageE0.Native]::IsNativeArm64()) { throw 'Expected native ARM64 PowerShell.' }
    if ([BackstageE0.Native]::SetThreadDpiAwarenessContext([IntPtr](-4)) -eq [IntPtr]::Zero) {
        throw 'Cannot set per-monitor DPI awareness.'
    }

    if ($Phase -eq 'Exercise') { Invoke-Exercise }
    else { $result.topology = Read-ConsoleTopology 'topology' }
    $result.ok = $true
} catch {
    $result.error = $_.ToString()
} finally {
    $pending = Join-Path $config.output "$Phase.pending"
    $finished = Join-Path $config.output "$Phase.json"
    $result | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $pending -Encoding UTF8
    Move-Item -LiteralPath $pending -Destination $finished
}
# Reserve both joined codes for completed workers. Exceptions while publishing
# the atomic result and workers with unknown descendant state use other codes.
if (-not $result.childrenJoined) { exit 1 }
if ($result.ok) { exit 0x2E21 }
exit 0x2E22
