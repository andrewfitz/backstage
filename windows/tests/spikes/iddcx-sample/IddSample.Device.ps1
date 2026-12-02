function Get-SamplePnpInstances {
    Get-PnpDevice -ErrorAction Stop | Where-Object { $_.InstanceId -match '^SWD\\BackstageE0Idd\\' }
}

function Assert-NewSamplePnpInstance {
    param([string]$InstanceId, [string[]]$PreviousInstances)

    if ($InstanceId -notmatch '^SWD\\BackstageE0Idd\\[a-z0-9_&-]+$' -or $InstanceId -in $PreviousInstances) {
        throw "PnP returned an unexpected or pre-existing sample instance: $InstanceId."
    }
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

function Get-OnlyExtendedSampleTarget {
    param([string]$InstanceId, [object[]]$Targets)

    $target = $Targets | Where-Object {
        -not $_.IsCloned -and ($_.Bounds.X -ne 0 -or $_.Bounds.Y -ne 0) -and
        $_.Bounds.Width -ge 384 -and $_.Bounds.Height -ge 384 -and
        [BackstageE0.Native]::GetDeviceInstanceId($_.AdapterPath) -eq $InstanceId
    } | Select-Object -First 1
    # IddCx's PNG target index has no documented mapping to the CCD target ID.
    if ($target -and @($Targets | Where-Object AdapterLuid -eq $target.AdapterLuid).Count -eq 1) { $target }
}

function Get-DisplayTopologySnapshot {
    param([object[]]$Targets)

    $paths = @($Targets | Sort-Object AdapterLuid, TargetId)
    ConvertTo-Json -InputObject $paths -Depth 4 -Compress
}

function Assert-SampleTargetUnchanged {
    param([object]$Target, [string]$InstanceId)

    $currentTargets = @([BackstageE0.Native]::ActiveTargets())
    $current = Get-OnlyExtendedSampleTarget -InstanceId $InstanceId -Targets $currentTargets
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
