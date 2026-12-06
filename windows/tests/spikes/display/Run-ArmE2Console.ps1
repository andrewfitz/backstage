#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ConfigPath,
    [Parameter(Mandatory)][ValidateSet('Baseline', 'Exercise', 'Restored', 'Cue')][string]$Phase
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($Phase -eq 'Cue') { [Console]::Error.WriteLine('E1 cue worker loading configuration') }
$config = Get-Content -LiteralPath $ConfigPath -Raw | ConvertFrom-Json
function Assert-WorkerPlatform {
    $native = switch -CaseSensitive ($config.platform) {
        'ARM64' { [BackstageE0.Native]::IsNativeArm64() }
        'x64' { [BackstageE0.Native]::IsNativeX64() }
        default { $false }
    }
    if (-not $native) { throw 'The worker is not native to the pinned platform.' }
}
if ($Phase -eq 'Cue') {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    $session = (Get-Process -Id $PID).SessionId
    if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or
        $session -eq 0 -or [Threading.Thread]::CurrentThread.GetApartmentState() -ne 'STA') {
        throw 'The frame cue requires the unelevated interactive STA worker.'
    }
    [Console]::Error.WriteLine('E1 cue worker loading Windows assemblies')
    Add-Type -AssemblyName WindowsBase, PresentationCore, System.Xaml
    $nativeReferences = @('System.dll', 'System.Drawing.dll', 'System.Windows.Forms.dll',
        [System.Windows.Int32Rect].Assembly.Location, [System.Windows.Media.Imaging.WmpBitmapDecoder].Assembly.Location,
        [System.Xaml.XamlReader].Assembly.Location)
    [Console]::Error.WriteLine('E1 cue worker compiling the native pattern fixture')
    Add-Type -Path (Join-Path $PSScriptRoot 'IddSample.Native.cs') -ReferencedAssemblies $nativeReferences
    [Console]::Error.WriteLine('E1 cue worker verifying the active console')
    Assert-WorkerPlatform
    if ($session -ne [BackstageE0.Native]::WTSGetActiveConsoleSessionId()) {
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
            [Console]::Error.WriteLine("E1 cue worker painting phase $framePhase")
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
            if ($config.PSObject.Properties['doctor'] -and $config.doctor -eq $true) {
                $release = "$ConfigPath.release-$framePhase"
                $holdDeadline = [Diagnostics.Stopwatch]::StartNew()
                if ([IO.File]::Exists($release)) { throw 'Doctor release arrived before the cue hold.' }
                $window.PaintFrame($framePhase)
                Assert-CueDisplay
                $paintedTicks = 1
                [Console]::WriteLine('holding')
                while (-not [IO.File]::Exists($release)) {
                    if ($holdDeadline.Elapsed.TotalSeconds -ge 35) { throw 'Doctor did not release the active cue.' }
                    Start-Sleep -Milliseconds 35
                    $window.PaintFrame($framePhase)
                    Assert-CueDisplay
                    $paintedTicks++
                }
                Assert-CueDisplay
                [Console]::WriteLine("held $paintedTicks")
            }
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
$result = [ordered]@{
    ok = $false; phase = $Phase; error = $null; topology = $null
    childrenJoined = $true; doctorObserverExit = 'not-started'
}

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

function Read-DoctorLifecycle([object[]]$Records) {
    $lifecycle = @($Records | Where-Object { $_.event -in 'e1-doctor-lifecycle', 'e1-doctor-cleanup' })
    $hasObservation = @($Records | Where-Object { $_.event -in 'e1-frame-doctor', 'e1-doctor-sample', 'e1-doctor-direct' }).Count -gt 0
    $observer = [ordered]@{ state = 'unverified'; starting = $null; running = $null; cleanup = $null }
    if (-not $lifecycle.Count -or $lifecycle[0].event -cne 'e1-doctor-lifecycle' -or
        $lifecycle[0].data.state -cne 'not-started') { return $observer }
    if ($lifecycle.Count -eq 1) {
        if (-not $hasObservation) { $observer.state = 'not-started' }
        return $observer
    }
    if ($lifecycle[1].event -cne 'e1-doctor-lifecycle' -or
        $lifecycle[1].data.state -cne 'starting' -or -not $lifecycle[1].data.home -or
        -not $lifecycle[1].data.taskName) { return $observer }
    $observer.starting = $lifecycle[1].data
    if ($lifecycle.Count -ge 3 -and $lifecycle[2].event -ceq 'e1-doctor-lifecycle') {
        $running = $lifecycle[2].data
        if ($running.state -cne 'running' -or
            $running.home -cne $lifecycle[1].data.home -or $running.taskName -cne $lifecycle[1].data.taskName -or
            ($running.trayPid -isnot [int] -and $running.trayPid -isnot [long]) -or $running.trayPid -le 0) {
            return $observer
        }
        $observer.running = $running
    } elseif ($hasObservation) {
        return $observer
    }
    $expectedCount = if ($observer.running) { 4 } else { 3 }
    if ($lifecycle.Count -ne $expectedCount -or $lifecycle[-1].event -cne 'e1-doctor-cleanup') { return $observer }
    $cleanup = $lifecycle[-1].data
    $observer.cleanup = $cleanup
    if ($cleanup.trayJoined -isnot [bool] -or -not $cleanup.trayJoined -or
        $cleanup.taskAbsent -isnot [bool] -or -not $cleanup.taskAbsent) { return $observer }
    $observer.state = 'verified'
    return $observer
}

function Read-DoctorEvidence([object[]]$Records, [object[]]$Frames) {
    $samples = @($Records | Where-Object event -eq 'e1-frame-doctor')
    $observer = Read-DoctorLifecycle $Records
    if ($samples.Count -ne 2 -or $observer.state -ne 'verified' -or -not $observer.running) {
        throw 'Doctor did not verify both cue observations and observer cleanup.'
    }
    for ($index = 0; $index -lt 2; $index++) {
        $sample = $samples[$index].data
        $frame = $Frames[$index]
        $generation = [uint64]0
        if ($sample.phase -ne $frame.phase -or $sample.trigger -ne $frame.trigger -or $sample.slot -ne 1 -or
            $sample.generation -isnot [string] -or $sample.generation -cnotmatch '^[1-9][0-9]{0,19}$' -or
            -not [uint64]::TryParse($sample.generation, [ref]$generation) -or
            [uint64]$sample.completedFrames -eq 0 -or $sample.paintedTicks -lt 2 -or $sample.state -cne 'flowing' -or
            ($sample.intervalMillis -isnot [int] -and $sample.intervalMillis -isnot [long]) -or $sample.intervalMillis -lt 90 -or
            ($sample.doctorExitCode -isnot [int] -and $sample.doctorExitCode -isnot [long]) -or $sample.doctorExitCode -ne 1 -or
            $sample.doctor.daemon.pid -ne $observer.running.trayPid -or $sample.doctor.home -cne $observer.running.home) {
            throw 'Doctor observation did not match the actively repainted cue and frame telemetry.'
        }
        foreach ($field in 'phase', 'trigger', 'target', 'frameNumber', 'filename', 'sha256') {
            if ($sample.matchedCue.$field -cne $frame.$field) {
                throw 'Doctor matched-cue evidence differed from the verified IddCx frame.'
            }
        }
    }
    if ($samples[0].data.generation -ne $samples[1].data.generation -or
        [uint64]$samples[0].data.completedFrames -ge [uint64]$samples[1].data.completedFrames) {
        throw 'Doctor frame work did not advance within the same swap-chain assignment.'
    }
    return [ordered]@{ samples = @($samples | ForEach-Object { $_.data }); observer = $observer.running; cleanup = $observer.cleanup }
}

function Read-DoctorSamples([object[]]$Records) {
    $summary = [ordered]@{ records = @(); rejected = 0; omitted = 0 }
    $remaining = 256KB
    foreach ($record in $Records) {
        if ($record.event -cnotin 'e1-doctor-sample', 'e1-doctor-direct') { continue }
        try {
            $sample = $record.data
            $expected = $sample.expected
            $cue = $sample.matchedCue
            $integers = @(
                $sample.phase, $sample.trigger, $sample.slot, $sample.attempt,
                $expected.trayPid, $expected.consoleSession, $cue.phase, $cue.trigger, $cue.frameNumber
            )
            if ($record.event -ceq 'e1-doctor-sample') {
                $integers += @($sample.startedMs, $sample.finishedMs, $sample.doctorExitCode)
                $validObservation = $sample.startedMs -ge 0 -and $sample.finishedMs -ge $sample.startedMs -and
                    $sample.doctor -is [pscustomobject]
            } else {
                $integers += $sample.observedMs
                $validObservation = $sample.observedMs -ge 0 -and $sample.point -cin 'before', 'after' -and
                    $sample.direct -is [pscustomobject] -and $sample.direct.ok -is [bool]
            }
            $identity = @($expected.home, $expected.instanceId, $expected.interfacePath)
            if (@($integers | Where-Object { $_ -isnot [int] -and $_ -isnot [long] }).Count -or
                @($identity | Where-Object { $_ -isnot [string] -or -not $_ -or $_.Length -gt 2048 }).Count -or
                $sample.phase -notin 0, 1 -or $sample.trigger -le 0 -or $sample.slot -ne 1 -or $sample.attempt -lt 1 -or
                $expected.trayPid -le 0 -or $expected.consoleSession -le 0 -or
                $cue.phase -ne $sample.phase -or $cue.trigger -ne $sample.trigger -or $cue.frameNumber -lt 0 -or
                $cue.target -isnot [string] -or $cue.target -notmatch '^S0_Ad[0-9a-f]{1,16}_T[0-9a-f]+$' -or
                $cue.filename -isnot [string] -or $cue.filename -notmatch '^[a-z0-9_]+\.(png|jxr)$' -or
                $cue.sha256 -isnot [string] -or $cue.sha256 -notmatch '^[a-f0-9]{64}$' -or -not $validObservation) {
                $summary.rejected++
                continue
            }
            $compact = ConvertTo-Json -InputObject $record -Depth 25 -Compress
            $size = [Text.Encoding]::UTF8.GetByteCount($compact)
        } catch {
            $summary.rejected++
            continue
        }
        if ($summary.records.Count -ge 16 -or $size -gt $remaining) {
            $summary.omitted++
            continue
        }
        $summary.records += $record
        $remaining -= $size
    }
    return $summary
}

function Read-DoctorLog([string]$Path) {
    $log = Get-Item -LiteralPath $Path
    if ($log.Length -gt 2MB -or ($log.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'The doctor stdout log exceeded its bounds or was redirected.'
    }
    $records = [Collections.Generic.List[object]]::new()
    $invalidLines = 0
    foreach ($line in Get-Content -LiteralPath $Path -Encoding UTF8) {
        try {
            $record = ConvertFrom-Json -InputObject $line -ErrorAction Stop
            if ($record -isnot [pscustomobject] -or -not $record.PSObject.Properties['event'] -or
                $record.event -isnot [string] -or -not $record.PSObject.Properties['data']) {
                $invalidLines++
                continue
            }
            $records.Add($record)
        } catch { $invalidLines++ }
    }
    return [ordered]@{ records = $records.ToArray(); invalidLines = $invalidLines }
}

function Get-E3PilotResult([string]$Mode, [ref]$EvidenceSha256) {
    $path = Join-Path $config.output 'E3Cursor\result.json'
    $file = Get-Item -LiteralPath $path
    if ($file.PSIsContainer -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $file.Length -le 0 -or $file.Length -gt 64KB) {
        throw 'Unexpected E3 repeat evidence.'
    }
    if ($null -ne $EvidenceSha256) {
        $stream = [IO.File]::Open($file.FullName, 'Open', 'Read', 'Read')
        try {
            if ($stream.Length -le 0 -or $stream.Length -gt 64KB) { throw 'Unexpected E3 result length.' }
            $buffer = [byte[]]::new([int]$stream.Length)
            $index = 0
            while ($index -lt $buffer.Length) {
                $read = $stream.Read($buffer, $index, $buffer.Length - $index)
                if (!$read) { throw 'E3 result ended before its declared length.' }
                $index += $read
            }
            if ($stream.ReadByte() -ne -1) { throw 'E3 result grew while being read.' }
        } finally { $stream.Dispose() }
        $sha = [Security.Cryptography.SHA256]::Create()
        try { $EvidenceSha256.Value = [BitConverter]::ToString($sha.ComputeHash($buffer)).Replace('-', '').ToLowerInvariant() }
        finally { $sha.Dispose() }
        $measurement = [Text.Encoding]::UTF8.GetString($buffer).TrimStart([char]0xfeff) | ConvertFrom-Json
    } else {
        $measurement = Get-Content -LiteralPath $file.FullName -Raw | ConvertFrom-Json
    }
    if ($measurement.cursorRepeatComplete -isnot [bool] -or $measurement.leaseRestored -isnot [bool] -or
        $measurement.allChildrenJoined -isnot [bool] -or $measurement.signature -cnotmatch '^[0-9a-f]{64}$') {
        throw 'Malformed E3 repeat disposition.'
    }
    if (!$measurement.leaseRestored -or !$measurement.allChildrenJoined) {
        throw 'The E3 repeat process or lease needs recovery.'
    }
    if ($measurement.cursorRepeatComplete) {
        $expectedPhase, $expectedTrials = switch -CaseSensitive ($Mode) {
            'cursor-repeat-baseline-1' { 'baseline', 1 }
            'cursor-repeat-guarded-smoke-2' { 'guarded-smoke', 2 }
            'cursor-repeat-guarded' { 'guarded', 10000 }
            default { throw 'Unexpected protected cursor mode.' }
        }
        $processNames = @($measurement.processes | ForEach-Object { $_.name } | Sort-Object)
        if ($measurement.identity.phase -cne $expectedPhase -or $measurement.identity.trials -ne $expectedTrials -or
            $measurement.identity.runNonce -cnotmatch '^[0-9a-f]{32}$' -or
            $measurement.identity.leaseNonce -cnotmatch '^[0-9a-f]{32}$' -or
            $measurement.guestRawInputWitness -isnot [bool] -or
            $measurement.guestRawInputWitness -ne ($expectedPhase -ceq 'baseline') -or
            ($expectedPhase -ceq 'baseline' -and $measurement.baselineRawInputSha256 -cnotmatch '^[0-9a-f]{64}$') -or
            $measurement.transcriptSha256 -cnotmatch '^[0-9a-f]{64}$' -or
            ($processNames -join ',') -cne 'control,events,observer,sink' -or
            @($measurement.processes | Where-Object {
                $_.joined -isnot [bool] -or !$_.joined -or $_.forced -isnot [bool] -or $_.forced -or
                $null -eq $_.exit -or $_.exit -ne 0 -or @($_.errors).Count
            }).Count) {
            throw 'The E3 repeat positive result lacks exact phase and joined process evidence.'
        }
    }
    return $measurement
}

function Read-Q35DefaultLeaseEvidence([object[]]$Records) {
    $expected = 'q35-default-lease-acquiring', 'q35-default-lease-acquire-result',
        'q35-default-lease-owner-closed', 'q35-default-lease-lingering',
        'q35-default-lease-expired', 'production-cleanup', 'complete'
    if (($Records.event -join ',') -cne ($expected -join ',') -or
        @($Records[0..4] | Where-Object { $_.data.slot -ne 1 }).Count -or
        $Records[1].data.ok -ne $true -or
        $Records[3].data.remainingMs -lt 1 -or $Records[3].data.remainingMs -gt 15000 -or
        ($Records[3].data.remainingMs + $Records[3].data.afterCloseMs) -lt 14000 -or
        $Records[4].data.naturalExpiry -ne $true -or
        $Records[4].data.afterCloseMs -lt 14000 -or $Records[4].data.afterCloseMs -gt 18000 -or
        $Records[5].data.allSlotsFree -ne $true -or
        $Records[5].data.originalTopologyRestored -ne $true -or
        $Records[5].data.originalSavedTopologyRestored -ne $true -or
        $Records[5].data.releaseErrors.Count -or $Records[6].data.ok -ne $true) {
        throw 'The Q35 lease-only run lacks ordered default-home acquisition, natural expiry, or restoration evidence.'
    }
    return $Records
}

function Invoke-Exercise {
    $exerciseMode = $config.exerciseMode
    if ($exerciseMode -isnot [string] -or
        $exerciseMode -cnotin @('e2', 'e1-firstparty', 'e1-firstparty-doctor', 'e1-q35-default-lease',
            'e2-scale-settings', 'e3-cursor', 'e3-focus', 'e8-pre-show')) {
        throw 'Expected one exact protected console exercise mode.'
    }
    $result.exerciseMode = $exerciseMode
    $e3Property = $config.PSObject.Properties['e3Cursor']
    if ($exerciseMode -ceq 'e3-cursor') {
        if ($null -eq $e3Property -or $e3Property.Value -isnot [pscustomobject]) {
            throw 'The protected E3 exercise requires its own cursor configuration.'
        }
    } elseif ($null -ne $e3Property) {
        throw 'Only the protected E3 exercise may carry cursor configuration.'
    }
    $focusProperty = $config.PSObject.Properties['e3Focus']
    if ($exerciseMode -ceq 'e3-focus') {
        if ($null -eq $focusProperty -or $focusProperty.Value -isnot [pscustomobject]) {
            throw 'The protected focus exercise requires its own configuration.'
        }
    } elseif ($null -ne $focusProperty) {
        throw 'Only the protected focus exercise may carry focus configuration.'
    }
    $scaleProperty = $config.PSObject.Properties['scaleSettingsSeconds']
    if ($exerciseMode -ceq 'e2-scale-settings') {
        # JSON integers are Int32 under Windows PowerShell 5.1 and Int64 under PowerShell 7.
        if ($null -eq $scaleProperty -or
            ($scaleProperty.Value -isnot [int] -and $scaleProperty.Value -isnot [long]) -or
            $scaleProperty.Value -lt 30 -or $scaleProperty.Value -gt 600) {
            throw 'The protected Settings scale trial requires its 30 to 600 second observation window.'
        }
    } elseif ($null -ne $scaleProperty) {
        throw 'Only the protected Settings scale trial may carry an observation window.'
    }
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
    $pinnedInterface = $pins + @($device.devicePath, $device.instanceId, $device.interfaceGuid)
    if ($exerciseMode -ceq 'e1-q35-default-lease') {
        if ($config.platform -cne 'x64' -or $config.q35Proof -ne $true) {
            throw 'The default-home lease-only exercise requires the pinned native Q35 console.'
        }
        $privateHome = Join-Path $out 'lease-only-home'
        New-Item -Path $privateHome -ItemType Directory | Out-Null
        Invoke-LoggedProbe $exerciseMode $probe (@($exerciseMode) + $pinnedInterface + @(
            $privateHome, (Join-Path $PSScriptRoot 'q35-console-proof.json')))
        $records = @(Get-Content -LiteralPath (Join-Path $out "$exerciseMode.stdout.txt") | ConvertFrom-Json)
        $result.leaseEvidence = @(Read-Q35DefaultLeaseEvidence $records)
        Assert-Baseline $exerciseMode
        return
    }
    if ($exerciseMode -ceq 'e8-pre-show') {
        $name = 'e8-pre-show'
        $privateHome = Join-Path $out 'e8-home'
        New-Item -Path $privateHome -ItemType Directory | Out-Null
        Invoke-LoggedProbe $name $probe (@($name) + $pinnedInterface + @($privateHome))
        Assert-Complete $name
        Assert-Baseline $name
        $records = @(Get-Content -LiteralPath (Join-Path $out "$name.stdout.txt") | ConvertFrom-Json)
        $proof = @($records | Where-Object event -ceq 'e8-pre-show-proof')
        $cleanup = @($records | Where-Object event -ceq 'production-cleanup')
        if ($proof.Count -ne 1 -or $proof[0].previousSuspendCount -ne 1 -or $proof[0].privateJob -ne $true -or
            $proof[0].hiddenVerified -ne $true -or
            $proof[0].fixtureNotForegroundAtShow -ne $true -or $proof[0].adoptionPrepared -ne $true -or
            $proof[0].processesJoined -ne $true -or $cleanup.Count -ne 1 -or
            $cleanup[0].data.allSlotsFree -ne $true -or $cleanup[0].data.originalTopologyRestored -ne $true -or
            $cleanup[0].data.originalSavedTopologyRestored -ne $true -or $cleanup[0].data.releaseErrors.Count) {
            throw 'E8 did not verify its fixed fixture stages and lease cleanup.'
        }
        $result.e8PreShow = $proof[0]
        return
    }
    if ($exerciseMode -ceq 'e2-scale-settings') {
        $name = 'scale-settings'
        Invoke-LoggedProbe $name $probe (@('e2-scale-settings') + $pinnedInterface +
            @([string]$scaleProperty.Value))
        Assert-Complete $name
        Assert-Baseline $name
        $receiptNames = @('scale-before', 'scale-192-observed', 'scale-restored')
        $receipts = @(Get-Content -LiteralPath (Join-Path $out "$name.stdout.txt") | ConvertFrom-Json |
            Where-Object { $_.event -cin $receiptNames })
        if (($receipts.event -join ',') -cne ($receiptNames -join ',') -or
            $receipts[0].data.scale.dpi -ne 144 -or $receipts[1].data.scale.dpi -ne 192 -or
            $receipts[2].data.scale.dpi -ne 144 -or
            $receipts[2].data.activeTopologyUnchanged -ne $true -or
            $receipts[2].data.savedTopologyUnchanged -ne $true) {
            throw 'Scale Settings evidence did not verify the observed selection and restoration.'
        }
        $result.scaleSettings = $receipts
        return
    }
    Invoke-LoggedProbe 'control-contract' $contract @($device.devicePath)
    Assert-Baseline 'control-contract'
    if ($exerciseMode -ceq 'e3-focus') {
        $focus = $config.e3Focus
        $runner = Join-Path $focus.stage 'run_e3_focus_control.py'
        Invoke-LoggedProbe 'e3-focus' $focus.python @('-I', '-B', $runner, $focus.config)
        $file = Get-Item -LiteralPath (Join-Path $config.output 'E3Focus\result.json')
        if (($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $file.Length -gt 64KB) {
            throw 'Unexpected E3 focus evidence.'
        }
        $measurement = Get-Content -LiteralPath $file.FullName -Raw | ConvertFrom-Json
        $children = @($measurement.processes)
        $expectedFocus = if ($focus.trials -eq 1) {
            $measurement.measurement.diagnostic -ceq 'guard interruption followed by fixture self-yield'
        } else {
            $focus.trials -in 2, 10000 -and $measurement.measurement.focus_cycles -eq $focus.trials -and
                $measurement.measurement.diagnostic -ceq 'guard interruptions followed by cooperative fixture recovery'
        }
        if ($measurement.diagnosticComplete -isnot [bool] -or !$measurement.diagnosticComplete -or
            $measurement.cleanupVerified -isnot [bool] -or !$measurement.cleanupVerified -or
            !$expectedFocus -or
            $children.Count -ne 3 -or (($children.name | Sort-Object) -join ',') -cne 'controller,observer,sink' -or
            @($children | Where-Object {
                $_.joined -isnot [bool] -or !$_.joined -or $null -eq $_.exit -or $_.exit -ne 0 -or
                    $_.forced -isnot [bool] -or $_.forced -or @($_.errors).Count
            }).Count) {
            throw 'The protected ordinary focus diagnostic or its child joins did not verify.'
        }
        Assert-Baseline 'e3-focus'
        $result.e3Focus = [ordered]@{ archiveSha256 = $focus.archiveSha256; measurement = $measurement }
        return
    }
    if ($exerciseMode -ceq 'e3-cursor') {
        $e3 = $e3Property.Value
        $repeat = $e3.PSObject.Properties['repeatMode']
        if ($repeat -and $repeat.Value) {
            $result.e3PilotRecoveryRequired = $true
            $result.e3Cursor = [ordered]@{ archiveSha256 = $e3.archiveSha256
                mode = $repeat.Value; operatorNonce = $e3.operatorNonce; measurement = $null }
            $cursor = Join-Path $e3.stage 'run_e3_cursor_repeat.py'
            try {
                Invoke-LoggedProbe 'e3-cursor-repeat' $e3.python @('-I', '-B', $cursor, $e3.config)
            } finally {
                if ($repeat.Value -ceq 'cursor-repeat-guarded') {
                    $resultSha256 = $null
                    $measurement = Get-E3PilotResult $repeat.Value ([ref]$resultSha256)
                    $result.e3Cursor.resultSha256 = $resultSha256
                } else {
                    $measurement = Get-E3PilotResult $repeat.Value
                }
                Assert-Baseline 'e3-cursor-repeat'
                $result.e3Cursor.measurement = $measurement
                $result.e3PilotRecoveryRequired = $false
            }
            if (!$measurement.cursorRepeatComplete) { throw 'E3 repeat did not reach its final authenticated acknowledgement.' }
            return
        }
        $runnerName = if ($e3.calibrationMode) { 'run_e3_calibration.py' } else { 'run_e3_cursor.py' }
        $cursor = Join-Path $e3.stage $runnerName
        Invoke-LoggedProbe 'e3-cursor' $e3.python @('-I', '-B', $cursor, $e3.config)
        $path = Join-Path $config.output 'E3Cursor\result.json'
        $file = Get-Item -LiteralPath $path
        if (($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $file.Length -gt 64KB) {
            throw 'Unexpected E3 cursor evidence.'
        }
        $measurement = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
        if ($e3.calibrationMode -cin @('lease-edge-setup', 'lease-edge-guarded-reset', 'lease-edge-64-guarded-reset')) {
            $needsGuard = $e3.calibrationMode -cne 'lease-edge-setup'
            if ($measurement.calibrationMode -cne $e3.calibrationMode -or
                $measurement.diagnosticComplete -ne $true -or $measurement.cursorResetVerified -ne $true -or
                $measurement.guardCommissioned -ne $needsGuard -or $measurement.inverseAttempted -ne $false -or
                $null -ne $measurement.inverseExact -or $measurement.calibrated -ne $false -or
                $measurement.cleanupVerified -ne $true) {
                throw 'The bounded owned edge setup or guarded callback evidence did not verify.'
            }
        } elseif ($e3.calibrationMode) {
            if ($measurement.calibrated -ne $true -or $measurement.cleanupVerified -ne $true -or
                $measurement.calibrationMode -cne $e3.calibrationMode) {
                throw 'E3 calibration did not show the exact paired motion and restored topology.'
            }
        } elseif ($measurement.commissioned -ne $true -or $measurement.cleanupVerified -ne $true -or
            $measurement.measurement.event -cne 'cursor-commissioned' -or
            $measurement.measurement.count -ne 1) {
            throw 'E3 did not show one commissioned callback and restored topology.'
        }
        Assert-Baseline 'e3-cursor'
        $result.e3Cursor = [ordered]@{ archiveSha256 = $e3.archiveSha256; measurement = $measurement }
        return
    }
    if ($exerciseMode -cin @('e1-firstparty', 'e1-firstparty-doctor')) {
        $doctor = $exerciseMode -ceq 'e1-firstparty-doctor'
        $name = 'e1-firstparty'
        $privateHome = Join-Path $out 'firstparty-home'
        New-Item -Path $privateHome -ItemType Directory | Out-Null
        $q35 = $config.q35Proof -eq $true
        if ($q35 -and ($config.platform -cne 'x64' -or $doctor)) { throw 'Unexpected Q35 frame exercise.' }
        $command = if ($q35) { 'e1-firstparty-q35' } else { $name }
        $frameArgs = @($command) + $pinnedInterface + @(
            $privateHome, $PSCommandPath, $config.frameCaptureDirectory,
            [string]$config.frameTriggers[0], [string]$config.frameTriggers[1], $config.frameMailbox)
        if ($q35) { $frameArgs += Join-Path $PSScriptRoot 'q35-console-proof.json' }
        if ($doctor) {
            $frameArgs += @((Join-Path $PSScriptRoot 'backstage.exe'), (Join-Path $PSScriptRoot 'backstage-tray.exe'))
            $result.doctorObserverExit = 'unverified'
        }
        try {
            Invoke-LoggedProbe $name $probe $frameArgs
        } finally {
            if ($doctor -and $result.childrenJoined) {
                try {
                    $doctorLog = Read-DoctorLog (Join-Path $out "$name.stdout.txt")
                    $result.doctorSamples = Read-DoctorSamples $doctorLog.records
                    $result.doctorSamples.invalidLines = $doctorLog.invalidLines
                    $result.doctorLifecycle = Read-DoctorLifecycle $doctorLog.records
                    if (-not $doctorLog.invalidLines) { $result.doctorObserverExit = $result.doctorLifecycle.state }
                } catch { $result.doctorEvidenceReadError = $_.ToString() }
            }
        }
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
        if ($doctor) { $result.doctorEvidence = Read-DoctorEvidence $records $frames }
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
    Assert-WorkerPlatform
    $pilotCursor = $config.PSObject.Properties['e3Cursor']
    if ($pilotCursor -and $pilotCursor.Value.PSObject.Properties['repeatMode']) {
        $current = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -Name CurrentBuildNumber, UBR
        $result.windowsBuild = "$($current.CurrentBuildNumber).$($current.UBR)"
        $pinnedBuild = $pilotCursor.Value.PSObject.Properties['windowsBuild']
        if (!$pinnedBuild -or $result.windowsBuild -cne $pinnedBuild.Value) {
            throw 'The limited E3 worker did not observe the pinned Windows servicing build.'
        }
    }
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
