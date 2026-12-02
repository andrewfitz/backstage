function Get-SamplePnpInstances {
    Get-PnpDevice -ErrorAction Stop | Where-Object { $_.InstanceId -match '^SWD\\BackstageE0Idd\\' }
}

function Assert-NewSamplePnpInstance {
    param([string]$InstanceId, [string[]]$PreviousInstances)

    if ($InstanceId -notmatch '^SWD\\BackstageE0Idd\\[a-z0-9_&-]+$' -or $InstanceId -in $PreviousInstances) {
        throw "PnP returned an unexpected or pre-existing sample instance: $InstanceId."
    }
}

function Get-SampleDeviceCreation {
    param($Device)

    [ordered]@{
        module = 'cfgmgr32.dll'
        enumerator = [BackstageE0.SampleDevice]::Enumerator
        parent = [BackstageE0.SampleDevice]::Parent
        requestedInstance = $Device.RequestedInstance
        createInfoSize = $Device.CreateInfoSize
        stage = $Device.OpenStage
        createHResult = $Device.CreateHResult
        callbackHResult = $Device.CallbackHResult
        callbackInstance = $Device.InstanceId
    }
}

function Resolve-NewSamplePnpInstance {
    param($Device, [string[]]$PreviousInstances)

    $prefix = "SWD\$([BackstageE0.SampleDevice]::Enumerator)\$($Device.RequestedInstance)"
    $instance = $Device.InstanceId
    if (-not $instance) {
        # If the callback omitted an ID, consider only exact IDs actually returned by PnP.
        $matchesByToken = @(Get-SamplePnpInstances | Where-Object {
            $_.InstanceId.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -and
            $_.InstanceId -notin $PreviousInstances
        })
        if ($matchesByToken.Count -gt 1) { throw "Multiple new PnP instances matched $prefix." }
        if (-not $matchesByToken.Count) { return }
        $instance = $matchesByToken[0].InstanceId
    }
    Assert-NewSamplePnpInstance -InstanceId $instance -PreviousInstances $PreviousInstances
    if (-not $instance.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "The PnP instance $instance does not match this run's requested instance."
    }
    $instance
}

function Remove-SamplePnpInstance {
    param([string]$InstanceId)

    Assert-NewSamplePnpInstance -InstanceId $InstanceId
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    do {
        $present = Get-PnpDevice -PresentOnly -ErrorAction Stop | Where-Object InstanceId -eq $InstanceId
        if (-not $present) { break }
        Start-Sleep -Milliseconds 250
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($present) { throw "The sample handle closed without unplugging $InstanceId." }

    # Handle closure unplugs the device. PnP can still retain a disconnected instance.
    if (Get-SamplePnpInstances | Where-Object InstanceId -eq $InstanceId) {
        & "$env:windir\System32\pnputil.exe" /remove-device $InstanceId | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "PnPUtil could not remove sample instance $InstanceId (exit $LASTEXITCODE)." }
    }
    if (Get-SamplePnpInstances | Where-Object InstanceId -eq $InstanceId) {
        throw "The disconnected sample instance remains registered: $InstanceId."
    }
}

function Get-RootSamplePnpInstances {
    Get-PnpDevice -ErrorAction Stop | Where-Object { $_.InstanceId -match '^ROOT\\BackstageE0IddRoot\\' }
}

function Assert-NewRootSamplePnpInstance {
    param([string]$InstanceId, [string[]]$PreviousInstances)

    if ($InstanceId -notmatch '^ROOT\\BackstageE0IddRoot\\[0-9a-f]{32}$' -or $InstanceId -in $PreviousInstances) {
        throw "Unexpected or pre-existing root device instance: $InstanceId."
    }
}

function Get-RootSampleDeviceCreation {
    param($Device)

    [ordered]@{
        module = 'setupapi.dll and newdev.dll'
        hardwareId = [BackstageE0.RootSampleDevice]::HardwareId
        requestedInstance = $Device.RequestedInstance
        registeredInstance = $Device.InstanceId
        stage = $Device.Stage
        win32Error = $Device.Win32Error
        restartRequired = $Device.RestartRequired
    }
}

function Remove-RootSamplePnpInstance {
    param([string]$InstanceId, [string[]]$PreviousInstances)

    Assert-NewRootSamplePnpInstance -InstanceId $InstanceId -PreviousInstances $PreviousInstances
    if (Get-RootSamplePnpInstances | Where-Object InstanceId -eq $InstanceId) {
        & "$env:windir\System32\pnputil.exe" /remove-device $InstanceId | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "PnPUtil could not remove root sample instance $InstanceId (exit $LASTEXITCODE)." }
    }
    if (Get-RootSamplePnpInstances | Where-Object InstanceId -eq $InstanceId) {
        throw "The root sample instance remains registered: $InstanceId."
    }
}

function Get-ExtendedSampleTarget {
    param([string]$InstanceId, [object[]]$Targets, [switch]$UseFrameCue)

    $eligible = $Targets | Where-Object {
        -not $_.IsCloned -and ($_.Bounds.X -ne 0 -or $_.Bounds.Y -ne 0) -and
        $_.Bounds.Width -ge 384 -and $_.Bounds.Height -ge 384 -and
        [BackstageE0.Native]::GetDeviceInstanceId($_.AdapterPath) -eq $InstanceId
    }
    if ($UseFrameCue) {
        foreach ($candidate in ($eligible | Sort-Object AdapterLuid, TargetId)) {
            $overlapping = $Targets | Where-Object {
                ($_.AdapterLuid -ne $candidate.AdapterLuid -or $_.TargetId -ne $candidate.TargetId) -and
                $_.Bounds.IntersectsWith($candidate.Bounds)
            }
            if (-not $overlapping) { return $candidate }
        }
        return
    }

    $target = $eligible | Select-Object -First 1
    # IddCx's PNG target index has no documented mapping to the CCD target ID.
    if ($target -and @($Targets | Where-Object AdapterLuid -eq $target.AdapterLuid).Count -eq 1) { $target }
}

function Get-DisplayTopologySnapshot {
    param([object[]]$Targets)

    $paths = @($Targets | Sort-Object AdapterLuid, TargetId)
    ConvertTo-Json -InputObject $paths -Depth 4 -Compress
}

function Assert-SampleTargetUnchanged {
    param([object]$Target, [string]$InstanceId, [switch]$UseFrameCue)

    $currentTargets = @([BackstageE0.Native]::ActiveTargets())
    $current = Get-ExtendedSampleTarget -InstanceId $InstanceId -Targets $currentTargets -UseFrameCue:$UseFrameCue
    if (-not $current -or (Get-DisplayTopologySnapshot @($Target)) -ne (Get-DisplayTopologySnapshot @($current))) {
        throw 'The selected sample target or its mode changed during frame verification.'
    }
}

function Wait-RestoredDisplayTopology {
    param([object[]]$Baseline, [Collections.IDictionary]$Report)

    $expected = Get-DisplayTopologySnapshot $Baseline
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    do {
        $Report.targetsAfterCleanup = @([BackstageE0.Native]::ActiveTargets())
        if ((Get-DisplayTopologySnapshot $Report.targetsAfterCleanup) -eq $expected) { return }
        Start-Sleep -Milliseconds 250
    } while ([DateTime]::UtcNow -lt $deadline)
    throw 'The console display paths, modes or placement differ from the baseline after cleanup.'
}
