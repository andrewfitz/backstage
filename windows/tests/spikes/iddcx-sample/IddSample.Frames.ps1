function Assert-FrameCuePlacement($Window, $Target) {
    $offset = [BackstageE0.PatternWindow]::Offset
    $edge = [BackstageE0.PatternWindow]::Edge
    $expected = [Drawing.Rectangle]::new($Target.Bounds.X + $offset, $Target.Bounds.Y + $offset, $edge, $edge)
    $actual = $Window.RectangleToScreen($Window.ClientRectangle)
    if (-not $actual.Equals($expected)) { throw "The cue's client bounds moved. Expected $expected. Found $actual." }
}

function Wait-IddSampleFrame {
    param(
        $Window,
        $Target,
        [ValidateRange(0, 1)][int]$Phase,
        [ValidateRange(1, 2147483647)][int]$Trigger,
        [ValidateRange(5, 120)][int]$FrameWaitSeconds = 15,
        [string]$CaptureKey,
        [string]$CaptureDirectory,
        [Collections.IDictionary]$Report,
        [Collections.IDictionary]$PreviousFrame,
        [switch]$UseFrameCue
    )

    $fingerprint = '^(?<target>S0_Ad(?<luid>[0-9a-f]{1,16})_T(?<index>[0-9a-f]+))_Frame(?<frame>\d+)_\d+_\d+\.(?<format>png|jxr)$'
    $observation = [ordered]@{ phase = $Phase; trigger = $Trigger; filesSeen = 0; dumpsSeen = 0 }
    $Report.capturePhases += $observation
    if ($UseFrameCue) { Assert-FrameCuePlacement $Window $Target }
    $Window.PaintFrame($Phase)
    New-ItemProperty -LiteralPath $CaptureKey -Name TriggerUniqueness -PropertyType DWord -Value $Trigger -Force | Out-Null
    $deadline = [DateTime]::UtcNow.AddSeconds($FrameWaitSeconds)
    do {
        if ($UseFrameCue) { Assert-FrameCuePlacement $Window $Target }
        $Window.PaintFrame($Phase)
        $matchedFrame = $null
        $files = @(Get-ChildItem -LiteralPath $CaptureDirectory -File)
        $observation.filesSeen = $files.Count
        $observation.dumpsSeen = 0
        foreach ($file in $files) {
            if ($file.Name -notmatch $fingerprint) { continue }
            $observation.dumpsSeen++
            $targetKey = $Matches.target
            $dumpAdapterLuid = [Convert]::ToUInt64($Matches.luid, 16)
            $dumpTargetIndex = $Matches.index
            $format = $Matches.format
            $frameNumber = [uint64]$Matches.frame
            if ($targetKey -notin $Report.observedDumpTargets) { $Report.observedDumpTargets += $targetKey }
            if (-not $UseFrameCue -and $dumpAdapterLuid -ne $Target.AdapterLuid) { continue }
            $otherDumpTarget = $PreviousFrame -and $targetKey -ne $PreviousFrame.target
            if ($PreviousFrame -and -not $otherDumpTarget -and $frameNumber -le $PreviousFrame.frameNumber) { continue }
            if (-not $UseFrameCue -and $otherDumpTarget) { continue }
            try {
                $matchesPattern = $Window.MatchesCapturedFrame($file.FullName, $Phase, $Target.Bounds.Width, $Target.Bounds.Height)
                if (-not $matchesPattern -and $otherDumpTarget) {
                    # An earlier phase can finish writing after the first target was selected.
                    $matchesPattern = $Window.MatchesCapturedFrame($file.FullName, 0, $Target.Bounds.Width, $Target.Bounds.Height)
                }
            } catch [System.Management.Automation.MethodInvocationException] {
                # A newly observed dump can still be getting written.
                $Report.lastCaptureDecodeError = $_.Exception.GetBaseException().Message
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
    throw "No matching IddCx swap-chain image for phase $Phase (trigger $Trigger, $($observation.dumpsSeen) dumps in $($observation.filesSeen) files). CCD adapter $($Report.ccdAdapterLuid). Observed dump targets: $($Report.observedDumpTargets -join ', ')."
}

function Measure-IddSampleFrames {
    param(
        $Window,
        $Target,
        [string]$InstanceId,
        [string]$CaptureKey,
        [string]$CaptureDirectory,
        [Collections.IDictionary]$Report,
        [ValidateRange(5, 120)][int]$FrameWaitSeconds = 15,
        [switch]$UseFrameCue
    )

    $Report.ccdAdapterLuid = ('0x{0:X}' -f $Target.AdapterLuid)
    $Report.observedDumpTargets = @()
    $Report.capturePhases = @()
    # IddCx can remember the last uniqueness value past a probe run.
    $firstTrigger = [int](1 + ([BitConverter]::ToUInt32([guid]::NewGuid().ToByteArray(), 0) % 2147483646))
    $capture = @{
        Window = $Window
        Target = $Target
        CaptureKey = $CaptureKey
        CaptureDirectory = $CaptureDirectory
        Report = $Report
        FrameWaitSeconds = $FrameWaitSeconds
        UseFrameCue = $UseFrameCue
    }

    $Window.Show()
    Assert-SampleTargetUnchanged -Target $Target -InstanceId $InstanceId -UseFrameCue:$UseFrameCue
    $first = Wait-IddSampleFrame @capture -Phase 0 -Trigger $firstTrigger
    Assert-SampleTargetUnchanged -Target $Target -InstanceId $InstanceId -UseFrameCue:$UseFrameCue
    $second = Wait-IddSampleFrame @capture -Phase 1 -Trigger ($firstTrigger + 1) -PreviousFrame $first
    Assert-SampleTargetUnchanged -Target $Target -InstanceId $InstanceId -UseFrameCue:$UseFrameCue
    if ($UseFrameCue) { Assert-FrameCuePlacement $Window $Target }
    if ($first.sha256 -eq $second.sha256) { throw 'The two pattern frames have the same digest.' }
    $first
    $second
}
