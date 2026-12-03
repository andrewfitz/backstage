#Requires -Version 5.1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Load only the case sequencing function. The regression must never start the
# console worker or invoke a Windows native display operation.
$tokens = $null
$errors = $null
$source = Join-Path $PSScriptRoot 'Run-ArmE2Console.ps1'
$ast = [System.Management.Automation.Language.Parser]::ParseFile($source, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
$exercise = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Invoke-Exercise'
}, $false)
if (-not $exercise) { throw 'Exercise function is absent.' }
. ([scriptblock]::Create($exercise.Extent.Text))

function Invoke-LoggedProbe([string]$Name, [string]$Program, [string[]]$ProbeArguments) {
    $calls.Add($Name)
    if ($Name -eq 'e2-100' -and $failure -eq 'probe') { throw 'injected probe error' }
}

function Get-Content([string]$LiteralPath) {
    if ((Split-Path -Leaf $LiteralPath) -eq 'e8-pre-show.stdout.txt') {
        '{"event":"e8-pre-show-proof","previousSuspendCount":1,"privateJob":true,"hiddenVerified":true,"fixtureNotForegroundAtShow":true,"adoptionPrepared":true,"processesJoined":true}'
        '{"event":"production-cleanup","data":{"allSlotsFree":true,"originalTopologyRestored":true,"originalSavedTopologyRestored":true,"releaseErrors":[]}}'
        return
    }
    if ((Split-Path -Leaf $LiteralPath) -eq 'result.json' -and $config.e3Cursor) {
        return ($e3Result | ConvertTo-Json -Compress)
    }
    if ((Split-Path -Leaf $LiteralPath) -ne 'discover.stdout.txt') {
        throw "Unexpected evidence read: $LiteralPath"
    }
    @{
        event = 'interface'
        data = @{
            devicePath = '\\?\ROOT#BACKSTAGEDISPLAY#0000#{75af3b33-656e-4d8b-b70a-2b58b93ebb38}'
            instanceId = 'ROOT\BACKSTAGEDISPLAY\0000'
            interfaceGuid = '{75af3b33-656e-4d8b-b70a-2b58b93ebb38}'
        }
    } | ConvertTo-Json -Compress
}

function Assert-Complete([string]$Name) {
    if ($Name -eq 'e2-100' -and $failure -eq 'completion') { throw 'injected completion error' }
}

function Assert-Baseline([string]$After) {
    if ($After -eq 'e2-100' -and $failure -eq 'baseline') { throw 'injected baseline error' }
}

$probe = 'probe'
$contract = 'contract'
$pins = @('computer', 'guid', 'mac')
$out = '.'
$result = @{}
$config = [pscustomobject]@{ firstPartyE1 = $false; firstPartyE1Doctor = $false; e3Cursor = $null }
foreach ($failure in 'probe', 'completion', 'baseline') {
    $calls = [Collections.Generic.List[string]]::new()
    $message = $null
    try { Invoke-Exercise }
    catch { $message = $_.Exception.Message }
    if ($message -ne "injected $failure error" -or ($calls -join ',') -ne 'discover,control-contract,e2-100') {
        throw "Later cases may have run after $failure failure. Calls: $($calls -join ','). Error: $message"
    }
}
Write-Output 'ARM E2 stops after a probe, completion or topology failure.'

function New-Item([string]$Path, [string]$ItemType) {
    if ((Split-Path -Leaf $Path) -ne 'e8-home' -or $ItemType -ne 'Directory') {
        throw 'Unexpected private directory in the E8 fixture test.'
    }
}
$config = [pscustomobject]@{ firstPartyE1 = $false; firstPartyE1Doctor = $false; e3Cursor = $null; e8PreShow = $true }
$calls.Clear()
Invoke-Exercise
if (($calls -join ',') -cne 'discover,e8-pre-show' -or $result.e8PreShow.hiddenVerified -ne $true) {
    throw 'Optional E8 did not follow the exact one-lease fixture sequence.'
}
$calls.Clear()
$config.firstPartyE1 = $true
$message = $null
try { Invoke-Exercise }
catch { $message = $_.Exception.Message }
if ($message -ne 'Select the protected E8 fixture separately.' -or $calls.Count) {
    throw 'Combined E8 and E1 selection reached the fixture launcher.'
}
$config = [pscustomobject]@{ firstPartyE1 = $false; firstPartyE1Doctor = $false; e3Cursor = $null }
Write-Output 'ARM E2 keeps the optional E8 fixture separate from install and input scenarios.'

$calls = [Collections.Generic.List[string]]::new()
$config.firstPartyE1Doctor = $true
$config.e3Cursor = [pscustomobject]@{ calibrationMode = 'lease-edge-64-guarded-reset' }
$message = $null
try { Invoke-Exercise }
catch { $message = $_.Exception.Message }
if ($message -ne 'FirstPartyE1Doctor requires FirstPartyE1.' -or $calls.Count) {
    throw 'Doctor selection without E1 reached the fixture launcher.'
}
$config.firstPartyE1 = $true
$message = $null
try { Invoke-Exercise }
catch { $message = $_.Exception.Message }
if ($message -ne 'Select only one protected first-party E1 or E3 exercise.' -or $calls.Count) {
    throw 'Combined E1 and E3 selection reached the fixture launcher.'
}

function Get-Item([string]$LiteralPath) {
    if ((Split-Path -Leaf $LiteralPath) -ne 'result.json') { throw 'Unexpected E3 evidence path.' }
    [pscustomobject]@{ Length = 256; Attributes = [IO.FileAttributes]::Normal }
}
$config = [pscustomobject]@{
    firstPartyE1 = $false; firstPartyE1Doctor = $false; output = '.'
    e3Cursor = [pscustomobject]@{
        archiveSha256 = 'worker-pin'; stage = '.'; python = 'python.exe'; config = 'e3.json'
        calibrationMode = 'lease-edge-64-guarded-reset'
    }
}
$e3Result = @{
    calibrationMode = 'lease-edge-64-guarded-reset'; diagnosticComplete = $true
    cursorResetVerified = $true; guardCommissioned = $true; inverseAttempted = $false
    inverseExact = $null; calibrated = $false; cleanupVerified = $true
}
Invoke-Exercise
if (($calls -join ',') -ne 'discover,control-contract,e3-cursor' -or
    $result.e3Cursor.archiveSha256 -ne 'worker-pin' -or $result.e3Cursor.measurement.calibrated) {
    throw 'The optional E3 exercise did not stay distinct from E1, E2 or inverse calibration.'
}
Write-Output 'ARM E3 mode is exclusive and emits its own protected exercise result.'

# Exercise the elevated runner's actual task lifecycle and cleanup gate
# without registering tasks or changing PnP state.
$runner = Join-Path $PSScriptRoot 'Invoke-ArmE2.ps1'
$FirstPartyE1 = $false
$FirstPartyE1Doctor = $false
$ast = [System.Management.Automation.Language.Parser]::ParseFile($runner, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
foreach ($functionName in 'Invoke-ConsolePhase', 'Remove-OwnedTask', 'Invoke-Cleanup', 'Invoke-ProtectedTeardown', 'Read-FrameRequests') {
    $definition = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $functionName
    }, $false)
    if (-not $definition) { throw "Missing lifecycle function $functionName." }
    . ([scriptblock]::Create($definition.Extent.Text))
}

function New-ScheduledTaskAction { }
function New-ScheduledTaskPrincipal { }
function New-ScheduledTaskSettingsSet { }
function Register-ScheduledTask { }
function Save-Report { }
function Get-ScheduledTaskInfo {
    $scheduler.reads++
    $lastRun = if ($scheduler.reads -eq 1) { 0 } else { $scheduler.lastRun }
    [pscustomobject]@{ LastRunTime = $lastRun; LastTaskResult = $scheduler.exitCode }
}
function Get-ScheduledTask { $task }
function Start-ScheduledTask {
    if ($report.exerciseProcessExit -ne 'unverified') {
        throw 'Exercise launch was observable before journaling ambiguity.'
    }
}
function Stop-ScheduledTask {
    $calls.Add('stop')
    if ($stopFails) { throw 'injected stop failure' }
}
function Unregister-ScheduledTask { $calls.Add('unregister') }
function Test-Path { $true }
function Start-Sleep { throw 'injected timeout while scheduler reports Ready with stale LastRunTime' }

$powerShell = 'powershell.exe'
$worker = 'worker.ps1'
$config = 'config.json'
$consoleOutput = '.'
$taskPrefix = 'trial'
$consoleSid = [pscustomobject]@{ Value = 'sid' }
$TaskWaitSeconds = 1
$E3CursorPin = $null
$plannedTasks = [Collections.Generic.List[string]]::new()
$report = @{
    exerciseProcessExit = 'not-started'; nativeProcessExit = 'not-started'; plannedTasks = @(); cleanupErrors = @()
    console = @{}; consoleTaskExit = @{}
}
$scheduler = @{ reads = 0; lastRun = 0; exitCode = 0 }
$task = [pscustomobject]@{
    State = 'Ready'; TaskPath = '\'
    Actions = @([pscustomobject]@{ Execute = $powerShell; Arguments = '"config.json"' })
}
$message = $null
try { Invoke-ConsolePhase 'Exercise' }
catch { $message = $_.Exception.Message }
if ($message -notlike 'injected timeout*' -or $report.exerciseProcessExit -ne 'unverified') {
    throw "Transient Ready was treated as process exit: $message."
}

foreach ($stopFails in $false, $true) {
    $calls = [Collections.Generic.List[string]]::new()
    $report.cleanupErrors = @()
    try { Remove-OwnedTask 'trial-Exercise' }
    catch { if (-not $stopFails -or $_.Exception.Message -ne 'injected stop failure') { throw } }
    Invoke-ProtectedTeardown { $calls.Add('remove driver, package or certificate') }
    if (($calls -join ',') -ne 'stop' -or $report.cleanupErrors.Count -ne 1) {
        throw "Ambiguous stop advanced to teardown: $($calls -join ',')."
    }
}
$report.exerciseProcessExit = 'verified'
$report.cleanupErrors = @()
$calls = [Collections.Generic.List[string]]::new()
Invoke-ProtectedTeardown { $calls.Add('remove') }
if (($calls -join ',') -ne 'remove' -or $report.cleanupErrors.Count) {
    throw 'Verified process exit did not permit teardown.'
}
Write-Output 'ARM E2 retains privileged resources after an ambiguous timeout or stop.'

function Get-Item { [pscustomobject]@{ Attributes = [IO.FileAttributes]::Normal; Length = 250 } }
function Get-Content { $completion | ConvertTo-Json -Compress }
$ArchiveSha256 = 'pinned-archive'
$completion = @{
    phase = 'Exercise'; ok = $true; childrenJoined = $true; error = 'injected worker failure'
    inputEvidence = @{ archiveSha256 = $ArchiveSha256 }
}

foreach ($case in @(
    @{ ok = $true;  exitCode = 0x41306; authorized = $false } # SCHED_S_TASK_TERMINATED
    @{ ok = $false; exitCode = 0x2E21; authorized = $false } # mismatched result
    @{ ok = $true;  exitCode = 0x2E21; authorized = $true }
    @{ ok = $false; exitCode = 0x2E22; authorized = $true }
)) {
    $scheduler = @{ reads = 0; lastRun = 1; exitCode = $case.exitCode }
    $completion.ok = $case.ok
    $report.exerciseProcessExit = 'not-started'
    $report.cleanupErrors = @()
    $calls = [Collections.Generic.List[string]]::new()
    $message = $null
    try { $null = Invoke-ConsolePhase 'Exercise' }
    catch { $message = $_.Exception.Message }
    Invoke-ProtectedTeardown { $calls.Add('remove') }
    if (($report.exerciseProcessExit -eq 'verified') -ne $case.authorized -or
        ($calls.Count -eq 1) -ne $case.authorized -or
        ($null -eq $message) -ne ($case.authorized -and $case.ok) -or
        (-not $case.authorized -and $message -notlike '*no matching joined exit code*')) {
        throw "Worker record and scheduler code were not correctly bound: $($case.exitCode), $message."
    }
}
Write-Output 'ARM E2 requires the matching scheduler exit code even with a completed result file.'

$FirstPartyE1Doctor = $true
$completion.ok = $false
$completion | Add-Member -NotePropertyName doctorObserverExit -NotePropertyValue 'unverified'
foreach ($observerState in 'unverified', 'verified', 'not-started') {
    $completion.doctorObserverExit = $observerState
    $scheduler = @{ reads = 0; lastRun = 1; exitCode = 0x2E22 }
    $report.exerciseProcessExit = 'not-started'
    $report.cleanupErrors = @()
    $calls = [Collections.Generic.List[string]]::new()
    try { $null = Invoke-ConsolePhase 'Exercise' } catch { }
    Invoke-ProtectedTeardown { $calls.Add('remove') }
    if (($report.exerciseProcessExit -eq 'unverified') -ne ($observerState -eq 'unverified') -or
        ($calls.Count -eq 0) -ne ($observerState -eq 'unverified')) {
        throw 'Privileged teardown did not respect the private observer cleanup state.'
    }
}
$FirstPartyE1Doctor = $false
Write-Output 'ARM E1 retains protected resources if doctor observer cleanup is unverified.'

$E3CursorPin = @{ pilot = @{} }
$completion.ok = $true
foreach ($case in @(
    @{ recoveryRequired = $null; authorized = $false },
    @{ recoveryRequired = $true; authorized = $false },
    @{ recoveryRequired = 'false'; authorized = $false },
    @{ recoveryRequired = $false; authorized = $true }
)) {
    $completion.Remove('e3PilotRecoveryRequired')
    if ($null -ne $case.recoveryRequired) {
        $completion.e3PilotRecoveryRequired = $case.recoveryRequired
    }
    $scheduler = @{ reads = 0; lastRun = 1; exitCode = 0x2E21 }
    $report.exerciseProcessExit = 'not-started'
    $report.cleanupErrors = @()
    $calls = [Collections.Generic.List[string]]::new()
    try { $null = Invoke-ConsolePhase 'Exercise' } catch { }
    Invoke-ProtectedTeardown { $calls.Add('remove') }
    if (($report.exerciseProcessExit -eq 'verified') -ne $case.authorized -or
        ($calls.Count -eq 1) -ne $case.authorized) {
        throw 'E3 pilot protected teardown did not require a resolved lease and replay disposition.'
    }
}
$E3CursorPin = $null
Write-Output 'ARM E3 pilot retains protected resources until its lease and replay disposition are verified.'

$report.exerciseProcessExit = 'verified'
$report.nativeProcessExit = 'verified'
$report.cleanupErrors = @()
$calls = [Collections.Generic.List[string]]::new()
$task | Add-Member -NotePropertyName TaskName -NotePropertyValue 'trial-Baseline'
$tasks = @{ 'trial-Baseline' = $task }
function Get-ScheduledTask([string]$TaskName) {
    $calls.Add("lookup $TaskName")
    $tasks[$TaskName]
}
function Unregister-ScheduledTask($InputObject, [switch]$Confirm) {
    $calls.Add("remove $($InputObject.TaskName)")
    $tasks.Remove($InputObject.TaskName)
}
foreach ($name in @('trial-Baseline')) {
    Invoke-Cleanup "Remove scheduled task $name" { Remove-OwnedTask $name }
}
if ($tasks.Count -or $report.cleanupErrors.Count -or
    ($calls -join ',') -ne 'lookup trial-Baseline,remove trial-Baseline,lookup trial-Baseline') {
    throw 'The cleanup label shadowed the actual owned task name or skipped readback.'
}
Write-Output 'ARM E2 verifies removal by the exact scheduled-task name.'

$report.nativeProcessExit = 'unverified'
$report.cleanupErrors = @()
$calls.Clear()
Invoke-Cleanup 'Remove next resource' { $calls.Add('remove') }
Invoke-ProtectedTeardown { $calls.Add('remove') }
if ($calls.Count -or $report.cleanupErrors.Count -ne 1) {
    throw 'Unverified native completion advanced to privileged cleanup.'
}
Write-Output 'ARM E2 retains resources after unverified native completion.'

$consoleSource = Join-Path $PSScriptRoot 'Run-ArmE2Console.ps1'
$consoleAst = [System.Management.Automation.Language.Parser]::ParseFile($consoleSource, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
$launcher = $consoleAst.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Invoke-LoggedProbe'
}, $false)
if (-not $launcher) { throw 'The console launcher is absent.' }
. ([scriptblock]::Create($launcher.Extent.Text))

function Start-Process {
    [pscustomobject]@{ ExitCode = $workerExit } | Add-Member -MemberType ScriptMethod -Name Dispose -Value {} -PassThru
}
foreach ($workerExit in @($null, 0, 17)) {
    $result.childrenJoined = $true
    $message = $null
    try { Invoke-LoggedProbe 'fixture' $powerShell @('fixture') }
    catch { $message = $_.Exception.Message }
    if ($result.childrenJoined -ne ($null -ne $workerExit) -or
        ($null -eq $message) -ne (($workerExit -is [int]) -and $workerExit -eq 0)) {
        throw "Console launcher accepted an unverified or failed exit: $workerExit, $message."
    }
}
Write-Output 'ARM E2 requires a typed console-process exit code after joining its descendants.'

# Use the actual bounded reader and an ordinary temporary mailbox. Only the
# registry effects are simulated, because this test can run on any host.
$bootstrap = Join-Path $PSScriptRoot 'Start-ArmE2Verified.ps1'
$bootstrapAst = [System.Management.Automation.Language.Parser]::ParseFile($bootstrap, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
$reader = $bootstrapAst.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Read-BoundedBytes'
}, $false)
if (-not $reader) { throw 'The bounded mailbox reader is absent.' }
. ([scriptblock]::Create($reader.Extent.Text))

$frameMailbox = [IO.Path]::GetTempFileName()
$graphicsKey = 'graphics'
$captureKey = 'capture'
$captureDirectory = 'capture-directory'
$frameTriggers = @(154, 155)
$expectedFrameRequests = "154`n155`n"
$report.frameCapture = @{ applied = @() }
$registry = @{
    CaptureFolder = $captureDirectory; TriggerUniqueness = 0
    CaptureCount = 1; SkipFrames = 1; ScaleFactor = 100; CaptureSessionID = 0
}
function Get-ItemProperty { $registry }
function Get-ItemPropertyValue { 0x2200 }
function Set-ItemProperty([string]$LiteralPath, [string]$Name, [int]$Value) {
    if ($LiteralPath -ne $captureKey -or $Name -ne 'TriggerUniqueness') { throw 'Unexpected registry write.' }
    $registry[$Name] = $Value
}

try {
    foreach ($badRequest in "155`n", "154`n155`n", ('1' * 33)) {
        [IO.File]::WriteAllText($frameMailbox, $badRequest)
        $rejected = $false
        try { Read-FrameRequests } catch { $rejected = $true }
        if (-not $rejected -or $registry.TriggerUniqueness -ne 0 -or $report.frameCapture.applied.Count) {
            throw 'The IddCx trigger accepted a request before its phase.'
        }
    }
    [IO.File]::WriteAllText($frameMailbox, '15')
    Read-FrameRequests
    if ($registry.TriggerUniqueness -ne 0) { throw 'The IddCx trigger accepted a partial request.' }
    [IO.File]::WriteAllText($frameMailbox, "154`n")
    Read-FrameRequests
    Read-FrameRequests
    if ($registry.TriggerUniqueness -ne 154 -or $report.frameCapture.applied.Count -ne 1) {
        throw 'The approved first IddCx trigger was skipped or repeated.'
    }
    [IO.File]::WriteAllText($frameMailbox, $expectedFrameRequests)
    Read-FrameRequests
    if ($registry.TriggerUniqueness -ne 155 -or ($report.frameCapture.applied -join ',') -ne '154,155') {
        throw 'The IddCx triggers were not applied in order.'
    }
} finally {
    [IO.File]::Delete($frameMailbox)
}
Write-Output 'ARM E1 accepts exactly the two pinned IddCx trigger requests in order.'

foreach ($functionName in 'Read-DoctorEvidence', 'Read-DoctorLifecycle') {
    $doctorEvidence = $consoleAst.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $functionName
    }, $false)
    if (-not $doctorEvidence) { throw "Doctor evidence verification is absent: $functionName." }
    . ([scriptblock]::Create($doctorEvidence.Extent.Text))
}

$frames = @(
    @{ phase = 0; trigger = 154; target = 's0_ad1_t1'; frameNumber = 19; filename = 'one.jxr'; sha256 = 'a' * 64 },
    @{ phase = 1; trigger = 155; target = 's0_ad1_t1'; frameNumber = 31; filename = 'two.jxr'; sha256 = 'b' * 64 }
)
$samples = @(foreach ($frame in $frames) {
    [pscustomobject]@{ event = 'e1-frame-doctor'; data = @{
        phase = $frame.phase; trigger = $frame.trigger; slot = 1; generation = '7'; completedFrames = $frame.frameNumber
        paintedTicks = 4; state = 'flowing'; intervalMillis = 100; doctorExitCode = 1; matchedCue = $frame
        doctor = @{ home = 'private'; daemon = @{ pid = 848 } }
    } }
})
$notStarted = [pscustomobject]@{ event = 'e1-doctor-lifecycle'; data = @{ state = 'not-started' } }
$starting = [pscustomobject]@{ event = 'e1-doctor-lifecycle'; data = @{ state = 'starting'; home = 'private'; taskName = 'private-task' } }
$running = [pscustomobject]@{ event = 'e1-doctor-lifecycle'; data = @{ state = 'running'; home = 'private'; taskName = 'private-task'; trayPid = 848 } }
$cleanup = [pscustomobject]@{ event = 'e1-doctor-cleanup'; data = @{ trayJoined = $true; taskAbsent = $true } }
$rawSample = [pscustomobject]@{ event = 'e1-doctor-sample'; data = @{} }
$history = @($notStarted, $starting, $running) + $samples + @($cleanup)
$jsonHistory = $history | ConvertTo-Json -Depth 10 -Compress | ConvertFrom-Json
$accepted = Read-DoctorEvidence $jsonHistory $frames
if ($accepted.samples.Count -ne 2 -or -not $accepted.cleanup.taskAbsent -or $accepted.observer.trayPid -ne 848) {
    throw 'Doctor evidence was not retained.'
}
foreach ($case in @(
    @{ history = @($notStarted); state = 'not-started' },
    @{ history = @($notStarted, $rawSample); state = 'unverified' },
    @{ history = @($notStarted, $starting); state = 'unverified' },
    @{ history = @($notStarted, $starting, $cleanup); state = 'verified' },
    @{ history = @($notStarted, $starting, $rawSample, $cleanup); state = 'unverified' },
    @{ history = @($cleanup, $notStarted, $starting); state = 'unverified' },
    @{ history = @($notStarted, $running, $cleanup); state = 'unverified' },
    @{ history = @($notStarted, $starting, $running); state = 'unverified' }
)) {
    if ((Read-DoctorLifecycle $case.history).state -ne $case.state) { throw 'Doctor observer lifecycle classified incorrectly.' }
}
$wrongCue = $frames[1].Clone()
$wrongCue.sha256 = 'c' * 64
foreach ($case in @(
    @{ records = $history[0..4]; message = '*observer cleanup*' },
    @{ records = @($notStarted, $starting, $running, $cleanup); message = '*both cue observations*' },
    @{ change = 'paintedTicks'; value = 1; message = '*repainted cue*' },
    @{ change = 'generation'; value = '8'; message = '*same swap-chain assignment*' },
    @{ change = 'generation'; value = '18446744073709551616'; message = '*repainted cue*' },
    @{ change = 'generation'; value = '007'; message = '*repainted cue*' },
    @{ change = 'generation'; value = 7; message = '*repainted cue*' },
    @{ change = 'completedFrames'; value = 19; message = '*same swap-chain assignment*' },
    @{ change = 'state'; value = 'unchanged'; message = '*repainted cue*' },
    @{ change = 'intervalMillis'; value = 89; message = '*repainted cue*' },
    @{ change = 'doctorExitCode'; value = 0; message = '*repainted cue*' },
    @{ change = 'doctor'; value = @{ home = 'other'; daemon = @{ pid = 848 } }; message = '*repainted cue*' },
    @{ change = 'matchedCue'; value = $wrongCue; message = '*differed from the verified IddCx frame*' },
    @{ change = 'trigger'; value = 154; message = '*repainted cue*' }
)) {
    $records = $history.Clone()
    if ($case.ContainsKey('records')) { $records = $case.records }
    if ($case.ContainsKey('change')) {
        $data = $samples[1].data.Clone()
        $data[$case.change] = $case.value
        $records[4] = [pscustomobject]@{ event = 'e1-frame-doctor'; data = $data }
    }
    $message = $null
    try { $null = Read-DoctorEvidence $records $frames }
    catch { $message = $_.Exception.Message }
    if ($message -notlike $case.message) { throw "Unexpected doctor evidence acceptance or rejection: $message" }
}
Write-Output 'ARM E1 requires repainted doctor observations, rising work within one assignment, and observer cleanup.'
