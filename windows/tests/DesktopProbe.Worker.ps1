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
    [int]$FixtureStartupTimeoutSeconds
)

$ErrorActionPreference = 'Stop'
$progressPath = [IO.Path]::ChangeExtension($ResultPath, 'progress')

function Write-WorkerStage([string]$Stage) {
    Add-Content -LiteralPath $progressPath -Value $Stage -Encoding Ascii -ErrorAction SilentlyContinue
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

function Find-Control($Root, [string]$Name) {
    $condition = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty, $Name)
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

function Invoke-FixtureWalk {
    Write-WorkerStage 'uia-preflight'
    Add-Type -AssemblyName WindowsBase, UIAutomationTypes, UIAutomationClient

    # The fixture should never start in a different user's or a locked desktop session.
    if ([BackstageDesktopProbe]::WTSGetActiveConsoleSessionId() -ne $result.guest.sessionId -or
        [BackstageDesktopProbe]::InputDesktopName() -ne 'Default') {
        throw 'The fixture walk requires the active, unlocked console session.'
    }

    $launcher = Join-Path $PSScriptRoot '..\fixtures\winforms\Run-Fixture.ps1'
    $arguments = '-NoProfile -NonInteractive -WindowStyle Hidden -STA -ExecutionPolicy RemoteSigned ' +
        "-File `"$launcher`" -RunId $RunId -OwnerProcessId $PID"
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
            $fixture = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList $arguments -WindowStyle Hidden -PassThru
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
            $null = Wait-Evidence { [BackstageDesktopProbe]::ScreenPixel($windowHandle, 24, 24) -eq 'EA34B9' } 'the first reserved colour'
            'EA34B9'
        }
        Add-Evidence 'invoke-button' {
            (Get-ControlPattern $mainWindow 'Increment' $invoke).Invoke()
            $null = Wait-Evidence { Find-Control $mainWindow 'Count: 1' } 'incremented counter'
            1
        }
        Add-Evidence 'changed-pixels' {
            $null = Wait-Evidence { [BackstageDesktopProbe]::ScreenPixel($windowHandle, 24, 24) -eq '24C78F' } 'the second reserved colour'
            '24C78F'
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
            $expand = [Windows.Automation.ExpandCollapsePattern]::Pattern
            (Get-ControlPattern $mainWindow 'Fixture menu' $expand).Expand()
            (Get-ControlPattern $mainWindow 'Run fixture action' $invoke).Invoke()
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
try {
    Write-WorkerStage 'native-compile'
    Add-Type -Path (Join-Path $PSScriptRoot 'DesktopProbe.Native.cs') -ReferencedAssemblies System.Drawing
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
        Invoke-FixtureWalk
    }
    $result.ok = $true
} catch {
    $result.error = $_.Exception.Message
}

Write-WorkerStage 'publish-result'
$json = $result | ConvertTo-Json -Depth 8
[IO.File]::WriteAllText("$ResultPath.tmp", $json, [Text.UTF8Encoding]::new($false))
[IO.File]::Move("$ResultPath.tmp", $ResultPath)
