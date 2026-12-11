# Native startup verification for Phase 2b

Use the same signed-in Windows account for both commands in a pinned,
disposable Windows 11 guest. Start from its unlocked console with the display
on. Use the trusted test distribution, including `backstage.exe` and
`backstage-tray.exe` side by side in a directory writable only by its trusted
maintainer. Run from the checkout root with a native Python that already has
the dependencies from `conformance/requirements.txt`.

In the account's ordinary medium-integrity console, run:

```powershell
$probeArgs = @(
  '--binary', 'C:\BackstageTests\startup-bin\backstage.exe',
  '--expected-computer-name', '<provisioned guest name>',
  '--expected-machine-guid', '<provisioned MachineGuid>',
  '--expected-mac-address', '<assigned NIC MAC>'
)
python .\windows\tests\spikes\startup\run.py prepare @probeArgs
```

Keep the printed trial directory. Prepare generates a private
`BACKSTAGE_HOME` and starts the daemon once to let it register its normal
interactive task. The captured `start` must exit and reach EOF on both
streams before the probe checks that the same tray PID and process creation
time are still live. The probe then stops it through the exact home and checks
that the inactive task matches the test executable, current SID and home.
A retained capture writer times out even if the immediate CLI has exited.

In an **existing elevated console for the same signed-in account**, set the
same `$probeArgs` and run:

```powershell
$trial = '<printed trial directory>'
python .\windows\tests\spikes\startup\run.py verify --trial $trial @probeArgs
```

The high-token trial checks that the daemon is initially absent, launches two
concurrent `backstage start` commands, and requires both JSON replies to name
the single live tray process for that exact home. Native token queries confirm
that the daemon has the console user's SID and an unelevated medium-integrity
token. A Windows input desktop query observes `Default` independently of
Backstage. The probe saves schema-validated `status` and `doctor` output and
checks the console power and guard fields when present. Missing fields yield
exit 3 and are listed in `verify.json`. An explicit `qualified: false` is
recorded as reported and requires a reason. The probe does not exercise
cursor or focus containment.

The two elevated starts receive a synthetic caller-environment sentinel.
The probe checks returned bytes and the transient `daemon.json` discovery
file while the exact tray is live. After joined cleanup it scans all
persistent trial files, including the now-readable `daemon.lock` marker.
All checks cover UTF-8 and both UTF-16 byte orders. This covers the startup
portion of the environment-isolation check. Propagation into a launched
app requires a separate fixture.

Verification uses the exact-home daemon stop, waits for its processes to
exit, deletes the verified per-home task with `SuiteTask.ps1`, and checks
that the task is absent. Evidence and the temporary directory are retained.
If the trial was prepared but verification was cancelled before it started,
run the same command with `cleanup` in place of `verify`.

## Observing display power separately

An active, unlocked `Default` desktop and a display power notification are
separate observations. Backstage's diagnostic booleans also read false
before a positive notification and after evidence is invalidated. Compare
the raw console and session notification values from the pinned medium
console account in a fresh Windows PowerShell process.

```powershell
$powerProbe = '<protected-source>\windows\tests\spikes\startup\Observe-DisplayPower.ps1'
& $powerProbe -ConsoleUserSid $consoleSid -ExpectedComputerName $guestName `
  -ExpectedMachineGuid $guestGuid -ExpectedMacAddress $guestMac
```

Capture its JSON stdout. For a deliberate wake test, add `-WakeOnce` after
reserving the test guest console. This makes one `SetThreadExecutionState`
call with `ES_DISPLAY_REQUIRED` and records its return value. The reset
does not select a power plan or request a continuous power override.
[Microsoft execution-state documentation](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-setthreadexecutionstate)

Each notice includes its native setting, DWORD size, value and boot tick.
For a valid DWORD, Windows reports 0 for off, 1 for on, and 2 for dim.
An off or dim sample followed by on supports a Windows-reported display
power transition. Missing or malformed notices leave that setting unknown.
A successful wake call alone establishes only acceptance of the idle timer
reset. [Microsoft power setting notifications](https://learn.microsoft.com/windows/win32/power/power-setting-guids)

If a test daemon is already running, collect its authenticated exact-home
`status` before and after the probe. Keep its PID, creation time and session
fixed. A contemporaneous native on notice paired with a false product
field points to a difference in observation or invalidation. A raw notice
from a separate run, or no notice, leaves the provider discrepancy open.

Portable assertions:

```powershell
python -m unittest discover -s windows/tests/spikes/startup -v
```
