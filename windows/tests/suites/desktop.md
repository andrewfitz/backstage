# Windows desktop mechanisms

Use the native Win32 fixture from [windows/fixtures/win32](../../fixtures/win32/README.md)
and the suite runner's dedicated Backstage profile and sessions. The display run
uses the profile's primary slot and one extra. The isolated run uses the child
desktop. Run each mode separately.

| Mac mechanisms | Windows coverage |
| --- | --- |
| `displays.sh`, `multidisplay.sh` | Allocate an extra slot, inspect its reservation, refuse cross-session moves and closes, protect the primary slot, move a two-window fixture in both directions, capture only its display, close with apps intact, reuse the slot, check session affinity, and exercise forced close on fixtures owned by this run. ColorSync registration, daemon restarts, fixed slot selection across separate homes, reservation timeout and grace expiry, crowding thresholds, and menu pagination are outside this run. |
| `strays.sh` | Check `recover --dry-run` excludes managed fixtures. The positive recovery path needs an independently placed unmanaged window and stays out of this run. |
| `watch.sh`, `focus.sh` | Check captured fixture ownership and use the independent Windows pixel and event recorders for desktop leak, foreground, and cursor checks. The Mac event-tap, physical keystroke, and active-menu stress cases require separate Windows input coverage. |
| `dock.sh` | Windows taskbar, notification area, and Alt-Tab behavior need their own shell observations. The suite checks isolated containment and user-output pixels. Those checks provide no taskbar-specific result. |
| `send.sh`, `autosend.sh` | Windows send and auto-send need a separately provisioned running desktop fixture and, for journaling, interruption and recovery. This suite leaves front windows, hotkeys, rules, and unrelated apps alone. |
| `appmode.sh` | Isolated UIA and capture use the ordinary Windows CLI. AppBundle, LaunchServices, and Unix socket checks are Mac-specific. This suite has no proxy transport or daemon startup and shutdown test. |

The live run uses managed launches and CLI requests only. Desktop non-interference
and suspended-state observations need separate evidence from a disposable guest.
Without an evidence directory the runner reports those cases as skipped. With
one supplied, missing, malformed, incomplete, or contradicted evidence fails.
Files are read as UTF-8, with an optional BOM. Keep the filenames below and their
relative recorder basenames together. The validator reads observations from disk
without executing the recorded commands.

## Non-interference evidence

Supply `desktop-display.json` or `desktop-isolated.json` for the selected mode.
The root has integer `version` 1, string `mode`, and a `non_interference`
object with these fields.

| Field | Value |
| --- | --- |
| `pid` | PID of the observed Win32 fixture. |
| `fixture_birth_100ns` | Creation FILETIME of that process from `GetProcessTimes`. |
| `run_nonce` | Fresh run identifier, encoded as 32 lowercase hexadecimal digits and passed to the event recorder. |
| `user_outputs` | Complete list of user-output names from the pre-allocation desktop inventory. Use the names in `pixels --list`, such as `DISPLAY1`. |
| `events`, `pixels`, `control` | Basenames of the original JSONL streams from `events.exe` for this PID, `pixels.exe` on every user output, and the pixel recorder for a separate visible positive-control flash on one of those outputs. |
| `events_exit`, `pixels_exit`, `control_exit` | Recorded process exit codes. |
| `operation_qpc` | Start and end Windows performance-counter ticks for the measured operation. Use `QueryPerformanceCounter` in the same guest and boot as both recorders. |

See the [recorders guide](../recorders/README.md) for recorder names,
invocation, and the Win32 fixture flash. Record a display fixture move or an
isolated fixture capture in an otherwise idle desktop. Install the event
recorder with `events.exe SECONDS FIXTURE_PID RUN_NONCE` after the fixture PID
is known. Wait for its `ready` record before starting the operation and keep
the recorder and fixture running past completion. Both recorder boundaries
must match the manifest PID, creation FILETIME, and run nonce. Their QPC values
must contain the full operation interval, and their foreground PIDs must
exclude the fixture. Include a presented frame before, during, and after the
operation on every user output. Confirm all presented frames are unmasked and
unaccumulated. A missing frame or failed capture leaves that interval
inconclusive. Cursor checks use the recorder's sampled position, shape, and
visibility. The observation covers the recorded interval and outputs only.

## Suspended display snapshots

The display evidence root also requires a nonempty `suspensions` array. Each
object has the fixture `pid`, a `trigger`, and three snapshots named `before`,
`suspended`, and `resumed`. Use `no-real-output`, `display-off`,
`console-switch`, `remote-desktop`, `graphics-reset`, `duplicate`, or
`backstage-only` for the trigger that was already observed. A bundle establishes
coverage for its recorded trigger cases. Phase 5h needs its own Remote Desktop,
console-switch, and graphics-reset coverage.

Each snapshot contains the following observations.

| Field | Value |
| --- | --- |
| `qpc`, `pid`, `process_creation_filetime` | Guest performance-counter tick, observed PID, and kernel process creation time from `GetProcessTimes`. |
| `attached_backstage_slots` | Active Backstage slots from native display-path inventory. Correlate the active target with the Backstage monitor's slot identity. |
| `windows` | Native top-level fixture windows. Record the HWND as integer `hwnd`, `title`, boolean `visible`, boolean `on_user_output`, and the managed `display` slot for the main window when shown. Derive visibility from Win32 and desktop composition state and check visible window bounds against all user or remote outputs. |
| `fixture_foreground` | Whether the foreground HWND belongs to this fixture. |
| `tree`, `screenshot` | Actual exit and parsed JSON stdout from PID-targeted `tree --json` and `screenshot` in the owner session, packaged as `{"exit": 0, "stdout": {...}}`. |
| `coordinate_refusal` | For `suspended` only, a previously recorded coordinate-command rejection for the same fixture, packaged as an exit code and parsed stdout. |

The suite verifies the same process and main HWND across the transition.
While suspended it requires zero attached Backstage slots and no visible fixture
windows. UIA must still expose `Counter`. Screenshot and coordinate operations
must return the typed `needs: "display"` failure. After resumption the fixture
must be shown on an attached managed slot and capture must succeed. The native
snapshots also check that the fixture is off user outputs and did not hold
foreground at those sampling points. The suite never initiates a topology,
power, console, or graphics change.
