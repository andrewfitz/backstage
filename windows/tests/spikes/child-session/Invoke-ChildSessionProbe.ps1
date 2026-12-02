[CmdletBinding()]
param(
    [ValidateSet('Inspect', 'Diagnose', 'Connect', 'EnableTemporarily')]
    [string]$Mode = 'Inspect',
    [switch]$ScheduleInteractive,
    [string]$OutputPath,
    [string]$ExpectedComputerName,
    [string]$ExpectedMachineGuid,
    [string]$ExpectedMacAddress,
    [switch]$NativeHost,
    [switch]$ExplicitDesktopSize,
    [switch]$CompileOnly
)

$ErrorActionPreference = 'Stop'
$runId = [guid]::NewGuid().ToString('N')
$runDirectory = Join-Path $env:LOCALAPPDATA "BackstageTests\ChildSession\$runId"
$utf8 = [Text.UTF8Encoding]::new($false)
if ($OutputPath) {
    $OutputPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputPath)
}

function New-ProbeError([string]$Stage, [long]$ErrorCode) {
    [ordered]@{ event = 'error'; stage = $Stage; code = $ErrorCode } | ConvertTo-Json -Compress
}

function Publish-ProbeResult([string[]]$Lines, [int]$Code) {
    if ($OutputPath) {
        $pending = "$OutputPath.$runId.tmp"
        [IO.File]::WriteAllLines($pending, $Lines, $utf8)
        Move-Item -LiteralPath $pending -Destination $OutputPath -Force
    }
    $Lines
    exit $Code
}

$pinArguments = @()
if ($NativeHost -and $Mode -eq 'Inspect' -and -not $CompileOnly) {
    Publish-ProbeResult @((New-ProbeError 'invalid_arguments' 1)) 1
}
if ($ExplicitDesktopSize -and -not $NativeHost) {
    Publish-ProbeResult @((New-ProbeError 'invalid_arguments' 1)) 1
}
if ($Mode -in 'Connect', 'EnableTemporarily' -and -not $CompileOnly) {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $principal = [Security.Principal.WindowsPrincipal]::new($identity)
        $elevated = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    } finally { $identity.Dispose() }
    if ($Mode -eq 'EnableTemporarily' -or $elevated) {
        Publish-ProbeResult @((New-ProbeError 'protected_prebuilt_supervisor_required' 1)) 1
    }
    $machineGuid = [guid]::Empty
    if ($ExpectedComputerName -notmatch '\A[A-Za-z0-9][A-Za-z0-9_-]{0,14}\z' -or
        -not [guid]::TryParse($ExpectedMachineGuid, [ref]$machineGuid) -or $machineGuid -eq [guid]::Empty -or
        $ExpectedMacAddress -notmatch '\A(?:[0-9A-Fa-f]{12}|(?:[0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2})\z') {
        Publish-ProbeResult @((New-ProbeError 'guest_identity_pins_required' 1)) 1
    }
    $pinArguments = @($ExpectedComputerName, $machineGuid.ToString('D'), ($ExpectedMacAddress -replace '[:-]'))
}

New-Item -Path $runDirectory -ItemType Directory | Out-Null

if ($ScheduleInteractive) {
    $taskName = "Backstage child-session probe $runId"
    $resultPath = Join-Path $runDirectory 'result.jsonl'
    $registered = $false
    $records = @()
    $code = 1
    try {
        $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
        try { $sid = $identity.User.Value }
        finally { $identity.Dispose() }
        $powerShell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
        $actionArgs = '-NoLogo -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy RemoteSigned ' +
            "-File `"$PSCommandPath`" -Mode $Mode -OutputPath `"$resultPath`""
        if ($CompileOnly) { $actionArgs += ' -CompileOnly' }
        if ($NativeHost) { $actionArgs += ' -NativeHost' }
        if ($ExplicitDesktopSize) { $actionArgs += ' -ExplicitDesktopSize' }
        if ($pinArguments.Count) {
            $actionArgs += " -ExpectedComputerName $($pinArguments[0]) -ExpectedMachineGuid $($pinArguments[1]) -ExpectedMacAddress $($pinArguments[2])"
        }
        $action = New-ScheduledTaskAction -Execute $powerShell -Argument $actionArgs
        $principal = New-ScheduledTaskPrincipal -UserId $sid -LogonType Interactive -RunLevel Limited
        $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Minutes 3) `
            -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
        Register-ScheduledTask -TaskName $taskName -Action $action -Principal $principal -Settings $settings | Out-Null
        $registered = $true
        Start-ScheduledTask -TaskName $taskName

        $elapsed = [Diagnostics.Stopwatch]::StartNew()
        while (-not (Test-Path -LiteralPath $resultPath -PathType Leaf)) {
            if ($elapsed.Elapsed.TotalSeconds -ge 190) {
                $info = Get-ScheduledTaskInfo -TaskName $taskName
                $records = @(New-ProbeError 'interactive_task_no_result' $info.LastTaskResult)
                break
            }
            Start-Sleep -Milliseconds 100
        }
        if (Test-Path -LiteralPath $resultPath -PathType Leaf) {
            $records = @(Get-Content -LiteralPath $resultPath)
            $code = ($records[-1] | ConvertFrom-Json).exit_code
        }
    } catch {
        $records += New-ProbeError 'interactive_task_dispatch' $_.Exception.HResult
    } finally {
        if ($registered) {
            Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
        }
        Remove-Item -LiteralPath $runDirectory -Recurse -ErrorAction SilentlyContinue
    }
    Publish-ProbeResult $records $code
}

$executable = Join-Path $runDirectory 'ChildSessionProbe.exe'
$sources = @(
    (Join-Path $PSScriptRoot 'ChildSessionProbe.cs')
    (Join-Path $PSScriptRoot 'ChildSessionSafety.cs')
    (Join-Path $PSScriptRoot 'LimitedNativeViewer.cs')
    (Join-Path $PSScriptRoot 'ScheduledLimitedWorker.cs')
)
$records = @()
$code = 1
$stage = 'compile'
try {
    Add-Type -Path $sources -ReferencedAssemblies 'System', 'System.Core', 'System.Drawing', 'System.Windows.Forms', 'Microsoft.CSharp' `
        -OutputAssembly $executable -OutputType ConsoleApplication
    if ($CompileOnly) {
        $records = @('{"event":"compile_ok"}')
        $code = 0
    } else {
        $stage = 'run_probe'
        $modeArguments = @($Mode) + $pinArguments
        if ($NativeHost) {
            $stage = 'stage_native_host'
            Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'RdpNativeHost.exe') -Destination $runDirectory
            $modeArguments += '--native-host'
            if ($ExplicitDesktopSize) { $modeArguments += '--desktop-1024x768' }
            $stage = 'run_probe'
        }
        $records = @(& $executable @modeArguments)
        $code = $LASTEXITCODE
    }
} catch {
    $records += New-ProbeError $stage $_.Exception.HResult
} finally {
    Remove-Item -LiteralPath $runDirectory -Recurse -ErrorAction SilentlyContinue
}
$records += [ordered]@{ event = 'process_exit'; exit_code = $code } | ConvertTo-Json -Compress
Publish-ProbeResult $records $code
