param(
    [Parameter(Mandatory)]
    [ValidateSet('Inventory', 'FixtureWalk')]
    [string]$Probe,
    [Parameter(Mandatory)]
    [string]$ResultPath,
    [Parameter(Mandatory)]
    [string]$RunId,
    [Parameter(Mandatory)]
    [long]$DeadlineTimestamp,
    [Parameter(Mandatory)]
    [int]$FixtureStartupTimeoutSeconds,
    [string]$PreparedManifestPath,
    [ValidatePattern('^[a-fA-F0-9]{64}$')][string]$PreparedManifestSha256,
    [switch]$KeepDisplayAwake
)

$ErrorActionPreference = 'Stop'
$progressPath = [IO.Path]::ChangeExtension($ResultPath, 'progress')

function Write-WorkerStage([string]$Stage) {
    Add-Content -LiteralPath $progressPath -Value $Stage -Encoding Ascii -ErrorAction SilentlyContinue
}

function Get-PreparedAssembly([string]$Directory, [string]$Name, [string]$Source, $Entry) {
    $dll = Join-Path $Directory "$Name.dll"
    $hash = (Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($hash -cne $Entry.sha256 -or (Get-FileHash -LiteralPath $Source -Algorithm SHA256).Hash -ine $Entry.sourceSha256) {
        throw "Prepared $Name does not match the manifest or current source."
    }
    Assert-BackstageTestImage -Path $dll -Machine 0x8664 -Dll
    @{ path = $dll; sha256 = $hash; sourceSha256 = $Entry.sourceSha256 }
}

function Wait-Evidence(
    [scriptblock]$Read,
    [string]$Description,
    [long]$Deadline = ([Diagnostics.Stopwatch]::GetTimestamp() + 5 * [Diagnostics.Stopwatch]::Frequency)
) {
    while ([Diagnostics.Stopwatch]::GetTimestamp() -lt $Deadline) {
        $value = & $Read
        if ($value) { return $value }
        Start-Sleep -Milliseconds 50
    }
    throw "Timed out waiting for $Description."
}

function Add-Evidence([string]$Name, [scriptblock]$Test) {
    try {
        $observed = & $Test
        $steps.Add([ordered]@{ name = $Name; passed = $true; observed = $observed })
    } catch {
        $steps.Add([ordered]@{ name = $Name; passed = $false; error = $_.Exception.Message })
        throw
    }
}

function Confirm-FixturePixel([IntPtr]$Window, [string]$Name, [string]$Expected, [string]$Description) {
    if (-not $result.Contains('pixelCapture')) { $result.pixelCapture = [ordered]@{} }
    $capture = [ordered]@{ expected = $Expected; attempts = 0; lastSample = $null }
    $result.pixelCapture[$Name] = $capture
    $null = Wait-Evidence {
        $capture.attempts++
        $capture.lastSample = [BackstageDesktopProbe]::ObserveScreenPixel($Window, 24, 24)
        $capture.lastSample.Color -ceq $Expected
    } $Description
    $Expected
}

function Find-Control($Root, [string]$Name, $ControlType) {
    $condition = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty, $Name)
    if ($ControlType) {
        $kind = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ControlTypeProperty, $ControlType)
        $condition = [Windows.Automation.AndCondition]::new($condition, $kind)
    }
    $Root.FindFirst([Windows.Automation.TreeScope]::Descendants, $condition)
}

function Find-Window([string]$Title, [int]$ProcessId) {
    $name = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty, $Title)
    $owner = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ProcessIdProperty, $ProcessId)
    $match = [Windows.Automation.AndCondition]::new($name, $owner)
    $root = [Windows.Automation.AutomationElement]::RootElement
    # Owned dialog and secondary windows may be nested under their fixture in the UIA tree.
    $window = $root.FindFirst([Windows.Automation.TreeScope]::Children, $match)
    if (-not $window -and $mainWindow) {
        $window = $mainWindow.FindFirst([Windows.Automation.TreeScope]::Descendants, $match)
    }
    $window
}

function Get-ControlPattern($Root, [string]$Name, $Pattern) {
    $element = Wait-Evidence { Find-Control $Root $Name } "control '$Name'"
    $element.GetCurrentPattern($Pattern)
}

function Wait-FixtureMenuAction($Root, [long]$Deadline) {
    $menuItem = [Windows.Automation.ControlType]::MenuItem
    $expandPattern = [Windows.Automation.ExpandCollapsePattern]::Pattern
    $invokePattern = [Windows.Automation.InvokePattern]::Pattern
    $lastState = 'unobserved'
    $lastError = $null
    $expandSucceeded = $false
    while ([Diagnostics.Stopwatch]::GetTimestamp() -lt $Deadline) {
        try {
            $menu = Find-Control $Root 'Fixture menu' $menuItem
            $expand = $null
            if ($menu -and $menu.TryGetCurrentPattern($expandPattern, [ref]$expand)) {
                $lastState = $expand.Current.ExpandCollapseState
                if ([Diagnostics.Stopwatch]::GetTimestamp() -ge $Deadline) { break }
                if ($lastState -eq 'Expanded') {
                    $item = Find-Control $Root 'Run fixture action' $menuItem
                    $invoke = $null
                    if ($item -and $item.Current.IsEnabled -and $item.TryGetCurrentPattern($invokePattern, [ref]$invoke) -and
                        [Diagnostics.Stopwatch]::GetTimestamp() -lt $Deadline) {
                        return $invoke
                    }
                } elseif (-not $expandSucceeded -and $lastState -in 'Collapsed', 'PartiallyExpanded') {
                    # A retry requires a fresh menu element that still reports it can expand.
                    try {
                        $expand.Expand()
                        $expandSucceeded = $true
                    } catch [InvalidOperationException] {
                        $lastError = $_.Exception.Message
                    }
                }
            }
        } catch [Windows.Automation.ElementNotAvailableException] {
            $lastError = $_.Exception.Message
        }
        Start-Sleep -Milliseconds 50
    }
    $message = "Timed out waiting for the expanded fixture menu and its action. Last menu state: $lastState."
    if ($lastError) { $message += " Last UI Automation error: $lastError" }
    throw $message
}

function Invoke-FixtureWalk {
    Write-WorkerStage 'uia-preflight'
    Add-Type -AssemblyName WindowsBase, UIAutomationTypes, UIAutomationClient

    # The fixture should never start in a different user's or a locked desktop session.
    if ([BackstageDesktopProbe]::WTSGetActiveConsoleSessionId() -ne $result.guest.sessionId -or
        [BackstageDesktopProbe]::InputDesktopName() -ne 'Default') {
        throw 'The fixture walk requires the active, unlocked console session.'
    }

    $launcher = Join-Path $PSScriptRoot '..\fixtures\winforms\Run-Fixture.ps1'
    $arguments = '-NoProfile -NonInteractive -STA -ExecutionPolicy RemoteSigned ' +
        "-File `"$launcher`" -RunId $RunId -OwnerProcessId $PID"
    if ($preparedFixture) {
        $arguments += " -PreparedAssemblyPath `"$($preparedFixture.path)`" -PreparedAssemblySha256 $($preparedFixture.sha256)"
    }
    $fixture = $null
    $mainWindow = $null
    $title = "Backstage fixture $RunId"
    $invoke = [Windows.Automation.InvokePattern]::Pattern
    $toggle = [Windows.Automation.TogglePattern]::Pattern

    Write-WorkerStage 'fixture-launch'
    $frequency = [Diagnostics.Stopwatch]::Frequency
    $startupStarted = [Diagnostics.Stopwatch]::GetTimestamp()
    # Leave time to clean up the child and write a result before the caller stops the task.
    $startupDeadline = [Math]::Min($startupStarted + $FixtureStartupTimeoutSeconds * $frequency, $DeadlineTimestamp - $frequency)
    $startup = [ordered]@{
        timeoutMilliseconds = [long][Math]::Max(0.0, ($startupDeadline - $startupStarted) * 1000.0 / $frequency)
    }
    $result.fixtureStartup = $startup
    try {
        try {
            if ([Diagnostics.Stopwatch]::GetTimestamp() -ge $startupDeadline) { throw 'The task deadline left no time to launch the fixture.' }
            $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $PSHOME 'powershell.exe'), $arguments)
            $start.UseShellExecute = $false
            $start.CreateNoWindow = $true
            $fixture = [Diagnostics.Process]::Start($start)
            $startup.processId = $fixture.Id
            Write-WorkerStage 'fixture-startup'
            $mainWindow = Wait-Evidence {
                if ($fixture.HasExited) {
                    $startup.exitCode = $fixture.ExitCode
                    throw "Fixture exited with code $($startup.exitCode) before creating its window."
                }
                Find-Window $title $fixture.Id
            } 'the fixture window' -Deadline $startupDeadline
        } catch {
            $steps.Add([ordered]@{ name = 'find-window'; passed = $false; error = $_.Exception.Message })
            throw
        } finally {
            $startup.elapsedMilliseconds = [long](([Diagnostics.Stopwatch]::GetTimestamp() - $startupStarted) * 1000.0 / $frequency)
        }
        $windowHandle = [IntPtr]$mainWindow.Current.NativeWindowHandle
        $steps.Add([ordered]@{ name = 'find-window'; passed = $true; observed = $windowHandle.ToInt64() })

        Write-WorkerStage 'fixture-walk'
        Add-Evidence 'initial-pixels' {
            $null = Wait-Evidence { Find-Control $mainWindow 'Count: 0' } 'the initial counter'
            Confirm-FixturePixel $windowHandle 'initial' 'EA34B9' 'the first reserved colour'
        }
        Add-Evidence 'invoke-button' {
            (Get-ControlPattern $mainWindow 'Increment' $invoke).Invoke()
            $null = Wait-Evidence { Find-Control $mainWindow 'Count: 1' } 'incremented counter'
            1
        }
        Add-Evidence 'changed-pixels' {
            Confirm-FixturePixel $windowHandle 'changed' '24C78F' 'the second reserved colour'
        }
        Add-Evidence 'set-text' {
            $value = Get-ControlPattern $mainWindow 'Fixture text' ([Windows.Automation.ValuePattern]::Pattern)
            $value.SetValue('Backstage UIA probe')
            $null = Wait-Evidence { $value.Current.Value -eq 'Backstage UIA probe' } 'the written text'
            $value.Current.Value
        }
        Add-Evidence 'select-list-item' {
            $item = Get-ControlPattern $mainWindow 'Alternative' ([Windows.Automation.SelectionItemPattern]::Pattern)
            $item.Select()
            $null = Wait-Evidence { $item.Current.IsSelected } 'the selected item'
            'Alternative'
        }
        Add-Evidence 'toggle-check-box' {
            $check = Get-ControlPattern $mainWindow 'Fixture toggle' $toggle
            $check.Toggle()
            $null = Wait-Evidence { $check.Current.ToggleState -eq 'On' } 'the toggle to be on'
            'On'
        }
        Add-Evidence 'invoke-menu' {
            $menuDeadline = [Math]::Min([Diagnostics.Stopwatch]::GetTimestamp() + 5 * $frequency, $DeadlineTimestamp)
            $action = Wait-FixtureMenuAction $mainWindow $menuDeadline
            $action.Invoke()
            $null = Wait-Evidence { Find-Control $mainWindow 'Menu invoked' } 'the menu action'
            'Menu invoked'
        }

        foreach ($target in @(
            @{ step = 'open-dialog'; button = 'Open dialog'; title = "Fixture dialog $RunId" },
            @{ step = 'open-second-window'; button = 'Open second window'; title = "Fixture second window $RunId" }
        )) {
            Add-Evidence $target.step {
                (Get-ControlPattern $mainWindow $target.button $invoke).Invoke()
                $opened = Wait-Evidence { Find-Window $target.title $fixture.Id } $target.title
                (Get-ControlPattern $opened 'Close fixture window' $invoke).Invoke()
                $null = Wait-Evidence { -not (Find-Window $target.title $fixture.Id) } "closure of $($target.title)"
                'opened and closed'
            }
        }
    } finally {
        if ($fixture) {
            if (-not $fixture.HasExited) { $fixture.Kill() }
            $fixture.Dispose()
        }
    }
}

$steps = [Collections.Generic.List[object]]::new()
$result = [ordered]@{ schema = 1; probe = $Probe; ok = $false; steps = $steps }
$preparedFixture = $null
try {
    if ($KeepDisplayAwake -and $Probe -ne 'FixtureWalk') { throw '-KeepDisplayAwake requires FixtureWalk.' }
    $nativeSource = Join-Path $PSScriptRoot 'DesktopProbe.Native.cs'
    if ([bool]$PreparedManifestPath -ne [bool]$PreparedManifestSha256) {
        throw 'Supply both the prepared manifest path and its SHA-256.'
    }
    if ($PreparedManifestPath) {
        Write-WorkerStage 'prepared-assembly-load'
        if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -or $env:PROCESSOR_ARCHITEW6432) {
            throw 'Prepared assemblies require a native AMD64 process.'
        }
        $manifestPath = (Resolve-Path -LiteralPath $PreparedManifestPath).Path
        $manifestHash = (Get-FileHash -LiteralPath $manifestPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($manifestHash -ine $PreparedManifestSha256) { throw 'Unexpected prepared manifest SHA-256.' }
        $manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
        if ($manifest.schema -ne 1 -or $manifest.architecture -cne 'x64') { throw 'Unexpected prepared assembly manifest.' }
        $directory = Split-Path -Parent $manifestPath
        . (Join-Path $PSScriptRoot '..\scripts\WindowsTestContext.ps1')
        $native = Get-PreparedAssembly $directory 'DesktopProbe.Native' $nativeSource $manifest.native
        if ($Probe -eq 'FixtureWalk') {
            $fixtureSource = Join-Path $PSScriptRoot '..\fixtures\winforms\PhaseZeroFixture.cs'
            $preparedFixture = Get-PreparedAssembly $directory 'PhaseZeroFixture' $fixtureSource $manifest.fixture
        }
        $result.preparedAssemblies = [ordered]@{
            manifestSha256 = $manifestHash; native = $native; fixture = $preparedFixture
        }
        Add-Type -Path $native.path
    } else {
        Write-WorkerStage 'native-compile'
        Add-Type -Path $nativeSource -ReferencedAssemblies System.Drawing
    }
    Write-WorkerStage 'desktop-preflight'
    $null = [BackstageDesktopProbe]::SetProcessDPIAware()
    $console = [BackstageDesktopProbe]::WTSGetActiveConsoleSessionId()
    $version = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        $principal = [Security.Principal.WindowsPrincipal]::new($identity)
        $result.guest = [ordered]@{
            edition = $version.EditionID
            build = [int]$version.CurrentBuildNumber
            processArchitecture = $env:PROCESSOR_ARCHITECTURE
            osArchitecture = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
            sessionId = (Get-Process -Id $PID).SessionId
            activeConsoleSessionId = if ($console -ne [uint32]::MaxValue) { $console } else { $null }
            elevated = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        }
    } finally {
        $identity.Dispose()
    }

    $enabled = $false
    $childId = [uint32]0
    $query = [BackstageDesktopProbe]::QueryChildSessions([ref]$enabled)
    $childQuery = [BackstageDesktopProbe]::QueryChildSessionId([ref]$childId)
    $result.capabilities = [ordered]@{
        childSessions = [ordered]@{
            queryError = $query
            enabled = if ($query -eq 0) { $enabled } else { $null }
            childSessionQueryError = $childQuery
            childSessionId = if ($childQuery -eq 0) { $childId } else { $null }
        }
        waveOutDeviceCount = [BackstageDesktopProbe]::waveOutGetNumDevs()
        pnputilAvailable = Test-Path -LiteralPath (Join-Path $env:SystemRoot 'System32\pnputil.exe') -PathType Leaf
    }

    $result.phase = 'desktop'
    $result.guest.inputDesktop = [BackstageDesktopProbe]::InputDesktopName()
    if ($result.guest.sessionId -eq 0 -or $result.guest.inputDesktop -ne 'Default' -or $result.guest.elevated) {
        throw 'The worker requires a signed-in desktop and a limited user token.'
    }

    if ($Probe -eq 'FixtureWalk') {
        $result.phase = 'walk'
        if ($result.guest.sessionId -ne $result.guest.activeConsoleSessionId) {
            throw 'The interactive task did not start in the active console session.'
        }
        if ($KeepDisplayAwake) {
            $result.displayHold = [ordered]@{
                previousFlags = [BackstageDesktopProbe]::HoldDisplayAwake()
                releasedFlags = $null
            }
        }
        try {
            Invoke-FixtureWalk
        } finally {
            if ($result.displayHold) {
                $result.displayHold.releasedFlags = [BackstageDesktopProbe]::RestoreExecutionState($result.displayHold.previousFlags)
            }
        }
    }
    $result.ok = $true
} catch {
    $result.error = $_.Exception.Message
}

Write-WorkerStage 'publish-result'
$json = $result | ConvertTo-Json -Depth 8
[IO.File]::WriteAllText("$ResultPath.tmp", $json, [Text.UTF8Encoding]::new($false))
[IO.File]::Move("$ResultPath.tmp", $ResultPath)
