[CmdletBinding()]
param(
    [ValidateSet('Inventory', 'FixtureWalk')]
    [string]$Probe = 'FixtureWalk',
    [ValidateRange(10, 300)]
    [int]$TimeoutSeconds = 60,
    [string]$OutputPath,
    [switch]$Observe,
    [ValidateRange(1, 300)]
    [int]$FixtureStartupTimeoutSeconds = 30
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'This probe requires Windows.' }

$runId = [guid]::NewGuid().ToString('N')
$runDirectory = Join-Path $env:LOCALAPPDATA "BackstageTests\$runId"
$taskName = "Backstage desktop probe $runId"
$resultPath = Join-Path $runDirectory 'result.json'
$script = Join-Path $PSScriptRoot 'DesktopProbe.Worker.ps1'
$powershell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$registered = $false
$result = $null

try {
    New-Item -Path $runDirectory -ItemType Directory | Out-Null
    # Both processes read the same Windows performance counter.
    $deadline = [Diagnostics.Stopwatch]::GetTimestamp() + $TimeoutSeconds * [Diagnostics.Stopwatch]::Frequency
    $actionArgs = '-NoProfile -NonInteractive -WindowStyle Hidden -MTA -ExecutionPolicy RemoteSigned ' +
        "-File `"$script`" -Probe $Probe -ResultPath `"$resultPath`" -RunId $runId " +
        "-DeadlineTimestamp $deadline -FixtureStartupTimeoutSeconds $FixtureStartupTimeoutSeconds"
    $action = New-ScheduledTaskAction -Execute $powershell -Argument $actionArgs
    $principal = New-ScheduledTaskPrincipal -UserId $identity.User.Value -LogonType Interactive -RunLevel Limited
    $limit = New-TimeSpan -Seconds ($TimeoutSeconds + 10)
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit $limit -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskName $taskName -Action $action -Principal $principal -Settings $settings | Out-Null
    $registered = $true
    Start-ScheduledTask -TaskName $taskName

    while (-not (Test-Path -LiteralPath $resultPath -PathType Leaf)) {
        if ([Diagnostics.Stopwatch]::GetTimestamp() -ge $deadline) {
            $info = Get-ScheduledTaskInfo -TaskName $taskName
            $exitCode = '{0:X8}' -f $info.LastTaskResult
            throw "Interactive task produced no result (Task Scheduler result 0x$exitCode). Check that the SSH account is signed in at the Windows desktop."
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
} finally {
    $identity.Dispose()
    if ($registered) {
        Stop-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
        Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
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
