[CmdletBinding()]
param(
    [ValidateSet('Inventory', 'FixtureWalk')]
    [string]$Probe = 'FixtureWalk',
    [ValidateRange(10, 300)]
    [int]$TimeoutSeconds = 60,
    [string]$OutputPath,
    [switch]$Observe,
    [ValidateRange(1, 300)]
    [int]$FixtureStartupTimeoutSeconds = 30,
    [string]$PreparedManifestPath,
    [ValidatePattern('^[a-fA-F0-9]{64}$')][string]$PreparedManifestSha256,
    [switch]$KeepDisplayAwake
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'This probe requires Windows.' }
if ($KeepDisplayAwake -and $Probe -ne 'FixtureWalk') { throw '-KeepDisplayAwake requires FixtureWalk.' }
if ([bool]$PreparedManifestPath -ne [bool]$PreparedManifestSha256) {
    throw 'Supply both the prepared manifest path and its SHA-256.'
}
if ($PreparedManifestPath) {
    $PreparedManifestPath = (Resolve-Path -LiteralPath $PreparedManifestPath).Path
}

function Get-DispatchTimeoutMessage([string]$State, [string]$Code) {
    $stateUnknown = $State -in '', 'Unknown'
    if ($State -eq 'Running' -or ($stateUnknown -and $Code -eq '0x00041301')) {
        return 'The interactive task was still running when the deadline expired.'
    }
    if ($State -eq 'Queued' -or ($stateUnknown -and $Code -eq '0x00041325')) {
        return 'The interactive task was still queued when the deadline expired.'
    }
    if ($State -eq 'Disabled') { return 'The interactive task is disabled.' }
    switch ($Code) {
        '0x80041320' { return 'Task Scheduler reports that the task account was signed out.' }
        '0x00041303' { return 'The interactive task did not start before the deadline.' }
        '0x00000000' {
            if ($State -eq 'Ready') { return 'The interactive task completed without publishing a result.' }
        }
    }
    return 'The interactive task produced no result before the deadline.'
}

$runId = [guid]::NewGuid().ToString('N')
$runDirectory = Join-Path $env:LOCALAPPDATA "BackstageTests\$runId"
$taskName = "Backstage desktop probe $runId"
$taskPath = '\'
$resultPath = Join-Path $runDirectory 'result.json'
$progressPath = [IO.Path]::ChangeExtension($resultPath, 'progress')
$script = Join-Path $PSScriptRoot 'DesktopProbe.Worker.ps1'
$powershell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$registered = $false
$result = $null
$dispatch = $null

try {
    New-Item -Path $runDirectory -ItemType Directory | Out-Null
    # Both processes read the same Windows performance counter.
    $deadline = [Diagnostics.Stopwatch]::GetTimestamp() + $TimeoutSeconds * [Diagnostics.Stopwatch]::Frequency
    $actionArgs = '-NoProfile -NonInteractive -WindowStyle Hidden -MTA -ExecutionPolicy RemoteSigned ' +
        "-File `"$script`" -Probe $Probe -ResultPath `"$resultPath`" -RunId $runId " +
        "-DeadlineTimestamp $deadline -FixtureStartupTimeoutSeconds $FixtureStartupTimeoutSeconds"
    if ($PreparedManifestPath) {
        $actionArgs += " -PreparedManifestPath `"$PreparedManifestPath`" -PreparedManifestSha256 $PreparedManifestSha256"
    }
    if ($KeepDisplayAwake) { $actionArgs += ' -KeepDisplayAwake' }
    $action = New-ScheduledTaskAction -Execute $powershell -Argument $actionArgs
    $principal = New-ScheduledTaskPrincipal -UserId $identity.User.Value -LogonType Interactive -RunLevel Limited
    $limit = New-TimeSpan -Seconds ($TimeoutSeconds + 10)
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit $limit -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskName $taskName -TaskPath $taskPath -Action $action -Principal $principal -Settings $settings | Out-Null
    $registered = $true
    Start-ScheduledTask -TaskName $taskName -TaskPath $taskPath

    while (-not (Test-Path -LiteralPath $resultPath -PathType Leaf)) {
        if ([Diagnostics.Stopwatch]::GetTimestamp() -ge $deadline) {
            $dispatch = [ordered]@{
                schedulerState = $null
                schedulerResult = $null
                workerStage = Get-Content -LiteralPath $progressPath -Tail 1 -ErrorAction SilentlyContinue
            }
            try {
                $task = Get-ScheduledTask -TaskName $taskName -TaskPath $taskPath -ErrorAction SilentlyContinue
                if ($task) { $dispatch.schedulerState = [string]$task.State }
                $info = Get-ScheduledTaskInfo -TaskName $taskName -TaskPath $taskPath -ErrorAction SilentlyContinue
                if ($info) {
                    $code = [long]$info.LastTaskResult -band [long][uint32]::MaxValue
                    $dispatch.schedulerResult = '0x{0:X8}' -f $code
                }
            } catch {
                # Scheduler diagnostics may be unavailable. Keep any worker progress.
            }
            throw (Get-DispatchTimeoutMessage $dispatch.schedulerState $dispatch.schedulerResult)
        }
        Start-Sleep -Milliseconds 100
    }
    $result = Get-Content -Raw -LiteralPath $resultPath | ConvertFrom-Json
    $result | Add-Member -NotePropertyName callerSessionId -NotePropertyValue (Get-Process -Id $PID).SessionId
} catch {
    $result = [ordered]@{
        schema = 1
        probe = $Probe
        ok = $false
        phase = 'dispatch'
        callerSessionId = (Get-Process -Id $PID).SessionId
        error = $_.Exception.Message
    }
    if ($dispatch) { $result.dispatch = $dispatch }
} finally {
    $identity.Dispose()
    if ($registered) {
        Stop-ScheduledTask -TaskName $taskName -TaskPath $taskPath -ErrorAction SilentlyContinue
        Unregister-ScheduledTask -TaskName $taskName -TaskPath $taskPath -Confirm:$false -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $runDirectory -PathType Container) {
        Remove-Item -LiteralPath $runDirectory -Recurse -ErrorAction SilentlyContinue
    }
}

$json = $result | ConvertTo-Json -Depth 8
if ($OutputPath) {
    $target = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputPath)
    [IO.File]::WriteAllText($target, $json, [Text.UTF8Encoding]::new($false))
}
$json
if (-not $result.ok -and -not $Observe) { exit 1 }
