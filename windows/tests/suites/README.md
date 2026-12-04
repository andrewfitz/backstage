# Local Windows mechanism suites

The shared [conformance suite](../../../conformance/README.md) checks the CLI contract. These suites exercise Windows-specific behavior and verify that the test fixtures and their daemon exit. Run them on Windows 11 build 26100 or later in the dedicated test guest using Python 3.10 or newer. Use an unlocked signed-in desktop with the Win32 fixture and the CLI and tray executables built from the same checkout.

| Mode | Guest prerequisite |
| --- | --- |
| `display` | A qualified cursor and focus guard, a working Backstage display driver, and an active, unlocked console. The native provider refuses display mode until the guard qualification is present. |
| `isolated` | A working Windows Pro or higher child-session backend, configured for the guest test user. |

Run from the repository root. Substitute the architecture under `windows\target` as needed. Use the computer name and MachineGuid recorded when the disposable guest was provisioned, and its distinct NIC MAC from the VM configuration. Pinning the MAC distinguishes the disposable clone from its source even when both Windows installations report the same name and MachineGuid.

```powershell
$cli = '.\windows\target\aarch64-pc-windows-msvc\debug\backstage.exe'
$fixture = '.\windows\fixtures\win32\out\BackstageWin32Fixture.exe'
$guest = @('--expected-computer-name', 'GUEST-NAME',
           '--expected-machine-guid', 'GUEST-GUID',
           '--expected-mac-address', 'GUEST-MAC')
python windows\tests\suites\run.py $cli --fixture $fixture --mode display --disposable-guest @guest
python windows\tests\suites\run.py $cli --fixture $fixture --mode isolated --disposable-guest @guest
```

Use `--list` to see the suites without running an executable. Offline evidence validators need no guest identity. Use repeated `--suite` arguments to select cases and `--fixture-arg` to supply additional fixture launch arguments. For an extended load run, select `--suite load` and set `--iterations` and `--soak-seconds`. Every live invocation creates a fresh result directory under `windows/test-results/mechanisms/`, or the parent supplied with `--output`.

- [Lifecycle](lifecycle.md) covers launch policy, session ownership, app exit, and idle stop.
- [Desktop](desktop.md) covers display allocation, move and close, mode restrictions, and independent suspension and user-output observations.
- [Senses](senses.md) covers UI Automation, input, pixel capture, DPI, and independent audio observations.
- [Load](load.md) covers concurrent launches and two-session input, capture, counter contention, and bounded soak.

Each suite has its own `BACKSTAGE_HOME`, throwaway profile environment, unique agent sessions, and `commands.jsonl` with exact CLI exits, stdout, stderr and scheduled-task check results. Preflight verifies the disposable home has no daemon or per-home task. Cleanup uses the Backstage stop command scoped to that home and waits for the daemon processes, including task-registration work, to exit. It removes the exact per-home task only when its principal SID, daemon path and custom-home arguments match, then verifies the task is absent. The runner verifies that the tracked fixtures exit and leaves the results and test state on disk for inspection. If cleanup fails, it reports the failure and stops starting further suites.

Use `--evidence DIR` with observations collected separately on the dedicated guest. The desktop and senses guides describe the checks and the raw recorder files. Run physical display changes, focus and keyboard observation, and audio endpoint checks as separate guest experiments. The suites consume their observations without changing Windows display settings, hooking the user's keyboard, or recording raw desktop audio.

| Exit | Outcome |
| --- | --- |
| `0` | Each selected suite passed all its checks. |
| `1` | An assertion, command, or cleanup failed. |
| `2` | Invalid invocation or unsupported host. |
| `3` | Checks passed with some coverage explicitly skipped. |
| `77` | Every selected suite was skipped. |
| `130` | The live run was interrupted. |

Read each suite's `result.json` and the run's `summary.json` for its outcome, errors and missing evidence. The Mac-only Dock, LaunchServices, AppKit, CoreGraphics and permission probes do not run on Windows. Forced daemon crash recovery, installer failure injection and rollback, in-place updates, two signed-in Windows users, and a Windows build/DPI matrix still require separate runs. Two agent sessions in this runner share one signed-in Windows user.
