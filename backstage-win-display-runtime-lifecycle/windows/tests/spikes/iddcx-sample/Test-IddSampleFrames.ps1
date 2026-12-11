Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'IddSample.Frames.ps1')

# Fixture payloads stand in for the native decoder. Filenames and hashes are real.
function New-Frame($Name, $Marker) {
    [IO.File]::WriteAllText((Join-Path $fixtureDirectory $Name), $Marker)
}

function New-ItemProperty {
    [CmdletBinding()]
    param($LiteralPath, $Name, $PropertyType, $Value, [switch]$Force)
    $triggers.Add([int]$Value)
}

function Assert-SampleTargetUnchanged {
    param($Target, $InstanceId, [switch]$UseFrameCue)
    $rechecks.Add([bool]$UseFrameCue)
}

function Assert-FrameCuePlacement($Window, $Target) {}

$window = [pscustomobject]@{}
$window | Add-Member -MemberType ScriptMethod -Name Show -Value {}
$window | Add-Member -MemberType ScriptMethod -Name PaintFrame -Value { param($Phase) }
$window | Add-Member -MemberType ScriptMethod -Name MatchesCapturedFrame -Value {
    param($File, $Phase, $Width, $Height)
    [IO.File]::ReadAllText($File) -eq "cue-$Phase"
}

$fixtureDirectory = Join-Path ([IO.Path]::GetTempPath()) ('backstage-idd-frames-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($fixtureDirectory)
try {
    New-Frame 'S0_Ad7635B8_T0_Frame43_120126_231316.jxr' 'cue-0'
    New-Frame 'S0_Ad7635B8_T0_Frame42_120126_231316.jxr' 'cue-1'
    New-Frame 'S0_Ad7635B8_T0_Frame46_120126_231317.jxr' 'cue-1'
    New-Frame 'S0_Ad7635B8_T1_Frame90_120126_231317.jxr' 'unrelated'
    New-Frame 'S0_Ad763727_T2_Frame101_120126_231318.png' 'plain-color-only'

    $triggers = [Collections.Generic.List[int]]::new()
    $rechecks = [Collections.Generic.List[bool]]::new()
    $target = [pscustomobject]@{
        AdapterLuid = 0x763727
        Bounds = [Drawing.Rectangle]::new(2048, 0, 2560, 1440)
    }
    $result = [ordered]@{}
    $measure = @{
        Window = $window
        Target = $target
        InstanceId = 'ROOT\BACKSTAGEE0IDDROOT\12345678901234567890123456789012'
        CaptureKey = 'mock registry'
        CaptureDirectory = $fixtureDirectory
        Report = $result
    }

    $frames = @(Measure-IddSampleFrames @measure -UseFrameCue)
    if ($frames.Count -ne 2 -or $frames[0].frameNumber -ne 43 -or $frames[1].frameNumber -ne 46) {
        throw 'Expected the two forward-ordered captures, skipping the earlier phase-one frame.'
    }
    foreach ($frame in $frames) {
        if ($frame.format -ne 'jxr' -or $frame.dumpAdapterLuid -ne '0x7635B8' -or $frame.dumpTargetIndex -ne '0') {
            throw 'Expected the JPEG XR cue mapping despite a different CCD adapter LUID.'
        }
        if ((Get-FileHash -LiteralPath (Join-Path $fixtureDirectory $frame.filename)).Hash -ne $frame.sha256) {
            throw 'The recorded hash does not identify the selected artifact.'
        }
    }
    if ($result.ccdAdapterLuid -ne '0x763727' -or $result.observedDumpTargets.Count -ne 3 -or
        $triggers.Count -ne 2 -or $triggers[0] -le 0 -or $triggers[1] -ne ($triggers[0] + 1) -or
        ($result.capturePhases.trigger -join ',') -ne ($triggers -join ',') -or
        $result.capturePhases[1].filesSeen -ne 5 -or $result.capturePhases[1].dumpsSeen -ne 5 -or
        $rechecks.Count -ne 3 -or $rechecks -contains $false) {
        throw 'Capture metadata, triggers, or topology checks were lost.'
    }

    New-Frame 'S0_Ad7635B8_T1_Frame110_120126_231318.jxr' 'cue-0'
    $rejected = $false
    try {
        Wait-IddSampleFrame -Window $window -Target $target -CaptureDirectory $fixtureDirectory -CaptureKey 'mock registry' -Report $result -Phase 1 -Trigger 21 -PreviousFrame $frames[0] -UseFrameCue
    } catch {
        $rejected = $_.Exception.Message -match 'different IddCx dump target'
    }
    if (-not $rejected) { throw 'A copy of the earlier cue under a different dump key passed.' }

    [IO.File]::WriteAllText((Join-Path $fixtureDirectory 'S0_Ad763727_T2_Frame101_120126_231318.png'), 'cue-0')
    $plain = Wait-IddSampleFrame -Window $window -Target $target -CaptureDirectory $fixtureDirectory -CaptureKey 'mock registry' -Report $result -Phase 0 -Trigger 22
    if ($plain.format -ne 'png' -or $plain.dumpAdapterLuid -ne $result.ccdAdapterLuid) {
        throw 'Plain color verification accepted a decoded cue from a different adapter LUID.'
    }
} finally { [IO.Directory]::Delete($fixtureDirectory, $true) }

Write-Host 'Matched JXR artifacts, strict plain PNG attribution, rechecks, and duplicate-key rejection passed.'
