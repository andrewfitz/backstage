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
$pilotReader = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Get-E3PilotResult'
}, $false)
if (-not $pilotReader) { throw 'E3 pilot result reader is absent.' }
. ([scriptblock]::Create($pilotReader.Extent.Text))

function Invoke-LoggedProbe([string]$Name, [string]$Program, [string[]]$ProbeArguments) {
    $calls.Add($Name)
    if ($Name -eq 'e2-100' -and $failure -eq 'probe') { throw 'injected probe error' }
    if ($Name -eq 'scale-settings') { $script:settingsArguments = $ProbeArguments }
    if ($Name -eq 'e1-firstparty') {
        $script:firstPartyArguments = $ProbeArguments
        throw 'fixture stopped before E1 native frame collection'
    }
}

function Get-Content([string]$LiteralPath) {
    if ((Split-Path -Leaf $LiteralPath) -eq 'e8-pre-show.stdout.txt') {
        '{"event":"e8-pre-show-proof","previousSuspendCount":1,"privateJob":true,"hiddenVerified":true,"fixtureNotForegroundAtShow":true,"adoptionPrepared":true,"processesJoined":true}'
        '{"event":"production-cleanup","data":{"allSlotsFree":true,"originalTopologyRestored":true,"originalSavedTopologyRestored":true,"releaseErrors":[]}}'
        return
    }
    if ((Split-Path -Leaf $LiteralPath) -eq 'scale-settings.stdout.txt') {
        '{"event":"scale-before","data":{"scale":{"dpi":144}}}'
        '{"event":"scale-192-observed","data":{"scale":{"dpi":192}}}'
        '{"event":"scale-restored","data":{"scale":{"dpi":144},"activeTopologyUnchanged":true,"savedTopologyUnchanged":true}}'
        return
    }
    if ((Split-Path -Leaf $LiteralPath) -eq 'result.json' -and $config.exerciseMode -ceq 'e3-cursor') {
        return ($e3Result | ConvertTo-Json -Depth 12 -Compress)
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
    if ($Name -eq 'scale-settings') { $settingsChecks.Add('complete') }
}

function Assert-Baseline([string]$After) {
    if ($After -eq 'e2-100' -and $failure -eq 'baseline') { throw 'injected baseline error' }
    if ($After -eq 'scale-settings') { $settingsChecks.Add('baseline') }
}

$probe = 'probe'
$contract = 'contract'
$pins = @('computer', 'guid', 'mac')
$out = '.'
$result = @{}
$config = [pscustomobject]@{ exerciseMode = 'e2' }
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

$expectedSettings = @('e2-scale-settings', 'computer', 'guid', 'mac',
    '\\?\ROOT#BACKSTAGEDISPLAY#0000#{75af3b33-656e-4d8b-b70a-2b58b93ebb38}',
    'ROOT\BACKSTAGEDISPLAY\0000', '{75af3b33-656e-4d8b-b70a-2b58b93ebb38}', '180')
$config = [pscustomobject]@{ exerciseMode = 'e2-scale-settings'; scaleSettingsSeconds = 180 }
$calls.Clear()
$settingsArguments = @()
$settingsChecks = [Collections.Generic.List[string]]::new()
$result = @{}
Invoke-Exercise
if (($calls -join ',') -cne 'discover,scale-settings' -or
    ($settingsChecks -join ',') -cne 'complete,baseline' -or
    ($settingsArguments -join ',') -cne ($expectedSettings -join ',') -or $result.scaleSettings.Count -ne 3) {
    throw 'The Scale Settings exercise did not use the exact one-lease path and joined completion checks.'
}
foreach ($invalid in @(
    [pscustomobject]@{ exerciseMode = 'e2-scale-settings' },
    [pscustomobject]@{ exerciseMode = 'e2-scale-settings'; scaleSettingsSeconds = 29 },
    [pscustomobject]@{ exerciseMode = 'e2-scale-settings'; scaleSettingsSeconds = 601 },
    [pscustomobject]@{ exerciseMode = 'e2-scale-settings'; scaleSettingsSeconds = '180' },
    [pscustomobject]@{ exerciseMode = 'e2'; scaleSettingsSeconds = 180 },
    [pscustomobject]@{ exerciseMode = 'e8-pre-show'; scaleSettingsSeconds = 180 })) {
    $config = $invalid
    $calls.Clear()
    $message = $null
    try { Invoke-Exercise }
    catch { $message = $_.Exception.Message }
    if ($message -notlike '*Settings scale trial*' -or $calls.Count) {
        throw "An invalid Settings scale configuration reached a probe. Error: $message"
    }
}
Write-Output 'ARM E2 routes the exclusive Scale Settings exercise directly to one pinned lease.'

function New-Item([string]$Path, [string]$ItemType) {
    if ((Split-Path -Leaf $Path) -cnotin @('e8-home', 'firstparty-home') -or $ItemType -ne 'Directory') {
        throw 'Unexpected private directory in the protected exercise test.'
    }
}
$runnerPath = Join-Path $PSScriptRoot 'Invoke-ArmE2.ps1'
$runnerAst = [System.Management.Automation.Language.Parser]::ParseFile($runnerPath, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join [Environment]::NewLine) }
$emitter = $runnerAst.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Save-ConsoleConfig'
}, $false)
if (-not $emitter) { throw 'The actual console config emitter is absent.' }
. ([scriptblock]::Create($emitter.Extent.Text))

function New-ConsoleConfigFixture([switch]$E8PreShow, [switch]$FirstPartyE1,
    [switch]$FirstPartyE1Doctor, [hashtable]$E3CursorPin, [hashtable]$E3FocusPin,
    [int]$ScaleSettingsSeconds = 0, [string]$ComputerName = 'computer') {
    $directory = Join-Path ([IO.Path]::GetTempPath()) ('backstage-e2-config-' + [guid]::NewGuid().ToString('N'))
    [IO.Directory]::CreateDirectory($directory) | Out-Null
    $config = Join-Path $directory 'config.json'
    $consoleOutput = $directory
    $consoleSid = @{ Value = 'fixture-sid' }
    $ExpectedComputerName = $ComputerName
    $machineGuid = 'fixture-guid'
    $mac = 'fixture-mac'
    $PinnedInputs = @{ 'probe.exe' = 'fixture-pin' }
    $ArchiveSha256 = 'fixture-archive'
    $report = @{ console = [ordered]@{}; signedDllSha256 = 'fixture-dll'; catalogSha256 = 'fixture-cat' }
    $consolePackage = Join-Path $directory 'signed-package'
    $captureDirectory = $null
    $frameTriggers = @(71011, 71012)
    $frameMailbox = $null
    $e3Config = Join-Path $directory 'e3.json'
    $X64Q35LeaseOnly = [Management.Automation.SwitchParameter]$false
    $platform = 'ARM64'
    $useQ35Proof = $false
    try {
        Save-ConsoleConfig
        return ([IO.File]::ReadAllText($config) | ConvertFrom-Json)
    } finally {
        [IO.File]::Delete($config)
        [IO.File]::Delete("$config.pending")
        [IO.Directory]::Delete($directory, $false)
    }
}
$config = New-ConsoleConfigFixture -E8PreShow
if ($config.exerciseMode -isnot [string] -or $config.exerciseMode -cne 'e8-pre-show' -or
    $null -ne $config.PSObject.Properties['e3Cursor']) {
    throw 'The protected emitter did not serialize an E8-only console configuration.'
}
foreach ($offMode in @((New-ConsoleConfigFixture), (New-ConsoleConfigFixture -E8PreShow:$false -FirstPartyE1:$false))) {
    if ($offMode.exerciseMode -cne 'e2' -or $null -ne $offMode.PSObject.Properties['e3Cursor'] -or
        $null -ne $offMode.PSObject.Properties['scaleSettingsSeconds']) {
        throw 'Unselected optional modes did not serialize as ordinary E2.'
    }
}
$scaleConfig = New-ConsoleConfigFixture -ScaleSettingsSeconds 180
if ($scaleConfig.exerciseMode -cne 'e2-scale-settings' -or $scaleConfig.scaleSettingsSeconds -ne 180 -or
    $null -ne $scaleConfig.PSObject.Properties['e3Cursor']) {
    throw 'The protected emitter did not serialize the exact Settings scale trial.'
}
$e8Fixture = $config
$config = $scaleConfig
$calls.Clear()
$settingsArguments = @()
$settingsChecks.Clear()
Invoke-Exercise
if (($calls -join ',') -cne 'discover,scale-settings' -or
    ($settingsArguments -join ',') -cne ($expectedSettings -join ',')) {
    throw 'The emitted Settings scale configuration did not reach its one-lease worker.'
}
$config = $e8Fixture
$fallbackConfig = New-ConsoleConfigFixture -ComputerName 'fallback'
if ($fallbackConfig.exerciseMode -cne 'e2' -or $fallbackConfig.computer -cne 'fallback' -or
    $null -ne $fallbackConfig.PSObject.Properties['e3Cursor']) {
    throw 'The fallback guest must take the same ordinary E2 path under its own pins.'
}
$e8Config = $config
$config = $fallbackConfig
$calls.Clear()
$failure = 'probe'
$message = $null
try { Invoke-Exercise }
catch { $message = $_.Exception.Message }
if (($calls -join ',') -cne 'discover,control-contract,e2-100' -or $message -ne 'injected probe error') {
    throw 'The fallback guest did not route to the ordinary protected E2 worker.'
}
$config = $e8Config
if ((New-ConsoleConfigFixture -FirstPartyE1).exerciseMode -cne 'e1-firstparty' -or
    (New-ConsoleConfigFixture -FirstPartyE1 -FirstPartyE1Doctor).exerciseMode -cne 'e1-firstparty-doctor') {
    throw 'The protected emitter lost the exact E1 mode.'
}
$calls.Clear()
Invoke-Exercise
if (($calls -join ',') -cne 'discover,e8-pre-show' -or $result.e8PreShow.hiddenVerified -ne $true) {
    throw 'Optional E8 did not follow the exact one-lease fixture sequence.'
}
$calls.Clear()
$config | Add-Member -NotePropertyName e3Cursor -NotePropertyValue ([pscustomobject]@{ stage = '.' })
$message = $null
try { Invoke-Exercise }
catch { $message = $_.Exception.Message }
if ($message -ne 'Only the protected E3 exercise may carry cursor configuration.' -or $calls.Count) {
    throw 'An E3 cursor configuration leaked into E8 fixture launch.'
}
$config = [pscustomobject]@{ exerciseMode = @('e8-pre-show', 'e1-firstparty') }
$message = $null
try { Invoke-Exercise }
catch { $message = $_.Exception.Message }
if ($message -ne 'Expected one exact protected console exercise mode.' -or $calls.Count) {
    throw 'Combined E8 and E1 selection reached the fixture launcher.'
}
Write-Output 'The real protected JSON emitter routes E8 alone and rejects malformed or combined modes.'

function Join-Path([AllowEmptyString()][string]$Path, [string]$ChildPath) {
    # The extracted function has no PSScriptRoot. Supply only its two pinned
    # sibling images from the fixture stage, leaving other path checks intact.
    if ($Path -eq '' -and $ChildPath -cin @('backstage.exe', 'backstage-tray.exe')) { $Path = '.' }
    Microsoft.PowerShell.Management\Join-Path -Path $Path -ChildPath $ChildPath
}
foreach ($doctorMode in $false, $true) {
    $config = New-ConsoleConfigFixture -FirstPartyE1 -FirstPartyE1Doctor:$doctorMode
    $calls.Clear()
    $result = @{ childrenJoined = $false }
    $firstPartyArguments = @()
    $message = $null
    try { Invoke-Exercise }
    catch { $message = $_.Exception.Message }
    $expectedTail = if ($doctorMode) { @('backstage.exe', 'backstage-tray.exe') } else { @() }
    $actualTail = if ($firstPartyArguments.Count -eq 15) {
        @($firstPartyArguments[13..14] | ForEach-Object { Split-Path -Leaf $_ })
    } else { @() }
    if (($calls -join ',') -cne 'discover,control-contract,e1-firstparty' -or
        $message -ne 'fixture stopped before E1 native frame collection' -or
        $firstPartyArguments.Count -ne $(if ($doctorMode) { 15 } else { 13 }) -or
        ($actualTail -join ',') -cne ($expectedTail -join ',')) {
        throw "E1/doctor dispatch changed for doctor=$doctorMode. Calls: $($calls -join ','). Arguments: $($firstPartyArguments.Count). Tail: $($actualTail -join ','). Error: $message"
    }
}
Write-Output 'The actual consumer preserves ordinary E1 and the two explicit doctor image arguments.'

$calls = [Collections.Generic.List[string]]::new()
$config = [pscustomobject]@{ exerciseMode = 'e3-cursor' }
$message = $null
try { Invoke-Exercise }
catch { $message = $_.Exception.Message }
if ($message -ne 'The protected E3 exercise requires its own cursor configuration.' -or $calls.Count) {
    throw 'An E3 mode without its config reached the fixture launcher.'
}
$config = [pscustomobject]@{ exerciseMode = 'e1-firstparty'; e3Cursor = [pscustomobject]@{ stage = '.' } }
$message = $null
try { Invoke-Exercise }
catch { $message = $_.Exception.Message }
if ($message -ne 'Only the protected E3 exercise may carry cursor configuration.' -or $calls.Count) {
    throw 'Combined E1 and E3 selection reached the fixture launcher.'
}

function Get-Item([string]$LiteralPath) {
    if ((Split-Path -Leaf $LiteralPath) -ne 'result.json') { throw 'Unexpected E3 evidence path.' }
    [pscustomobject]@{ FullName = $LiteralPath; PSIsContainer = $false; Length = 256; Attributes = [IO.FileAttributes]::Normal }
}
$config = New-ConsoleConfigFixture -E3CursorPin @{
    archiveSha256 = 'worker-pin'; stage = '.'; python = 'python.exe'; calibrationMode = 'lease-edge-64-guarded-reset'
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

foreach ($phase in 'baseline', 'guarded-smoke') {
    $trials = if ($phase -eq 'baseline') { 1 } else { 2 }
    $mode = "cursor-repeat-$phase-$trials"
    $config = New-ConsoleConfigFixture -E3CursorPin @{
        archiveSha256 = 'worker-pin'; stage = '.'; python = 'python.exe'; calibrationMode = 'lease-edge-64-guarded-reset'
        pilot = @{ repeatMode = $mode; operatorNonce = ('d' * 32); loopbackKey = ('e' * 64); windowsBuild = '26100.9974' }
    }
    if ($config.e3Cursor.windowsBuild -cne '26100.9974') {
        throw 'The protected emitter lost the pinned Windows servicing build.'
    }
    $e3Result = @{
        cursorRepeatComplete = $true; leaseRestored = $true; allChildrenJoined = $true
        signature = ('a' * 64); transcriptSha256 = ('b' * 64); baselineRawInputSha256 = ('c' * 64)
        guestRawInputWitness = ($phase -eq 'baseline')
        identity = @{ phase = $phase; trials = $trials; runNonce = ('a' * 32); leaseNonce = ('b' * 32) }
        processes = @('control', 'events', 'observer', 'sink' | ForEach-Object {
            @{ name = $_; joined = $true; forced = $false; exit = 0; errors = @() }
        })
    }
    $calls.Clear()
    $result = @{}
    Invoke-Exercise
    if (($calls -join ',') -cne 'discover,control-contract,e3-cursor-repeat' -or
        $result.e3PilotRecoveryRequired -ne $false -or $result.e3Cursor.mode -cne $mode -or
        $result.e3Cursor.operatorNonce -cne ('d' * 32) -or
        $null -ne $config.e3Cursor.PSObject.Properties['loopbackKey']) {
        throw 'The actual E3 repeat dispatch lost its mode, cleanup evidence, or secret scope.'
    }
}
Write-Output 'Both E3 repeat phases round-trip through the actual emitter, worker and result reader.'

# Exercise the elevated runner's actual task lifecycle and cleanup gate
# without registering tasks or changing PnP state.
$runner = Join-Path $PSScriptRoot 'Invoke-ArmE2.ps1'
$FirstPartyE1 = $false
$FirstPartyE1Doctor = $false
# Invoke-ArmE2.ps1 derives this at script scope; the extracted phase reads it.
$frameCaptureEnabled = $false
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
function New-ScheduledTaskSettingsSet([timespan]$ExecutionTimeLimit) {
    $scheduler.executionLimit = $ExecutionTimeLimit.TotalSeconds
}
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

$E3CursorPin = @{ pilot = @{ repeatMode = 'cursor-repeat-guarded-smoke-2'; windowsBuild = '26100.9974' } }
$completion.ok = $true
foreach ($case in @(
    @{ recoveryRequired = $null; authorized = $false },
    @{ recoveryRequired = $true; authorized = $false },
    @{ recoveryRequired = 'false'; authorized = $false },
    @{ recoveryRequired = $false; build = '26100.9711'; authorized = $false },
    @{ recoveryRequired = $false; build = $null; authorized = $false },
    @{ recoveryRequired = $false; authorized = $true }
)) {
    $completion.Remove('e3PilotRecoveryRequired')
    if ($null -ne $case.recoveryRequired) {
        $completion.e3PilotRecoveryRequired = $case.recoveryRequired
    }
    $completion.Remove('windowsBuild')
    if (!$case.ContainsKey('build')) { $completion.windowsBuild = '26100.9974' }
    elseif ($null -ne $case.build) { $completion.windowsBuild = $case.build }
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

foreach ($case in @(
    @{ mode = 'cursor-repeat-guarded'; phase = 'Exercise'; limit = 1875 },
    @{ mode = 'cursor-repeat-guarded'; phase = 'Restored'; limit = 16 },
    @{ mode = 'cursor-repeat-guarded-smoke-2'; phase = 'Exercise'; limit = 16 }
)) {
    $E3CursorPin = @{ pilot = @{ repeatMode = $case.mode } }
    $scheduler = @{ reads = 0; lastRun = 0; exitCode = 0 }
    $report.exerciseProcessExit = 'unverified'
    $message = $null
    try { $null = Invoke-ConsolePhase $case.phase } catch { $message = $_.Exception.Message }
    if ($message -notlike 'injected timeout*' -or $scheduler.executionLimit -ne $case.limit) {
        throw 'Full cursor budget was applied outside the full Exercise phase or skipped.'
    }
}
$E3CursorPin = $null
Write-Output 'Only the full guarded cursor Exercise receives the extended scheduler limit.'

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
