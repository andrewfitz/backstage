# Lifecycle and session ownership

Run this Windows live suite with a dedicated Backstage state directory and a
repeat-launchable fixture that accepts a normal close request. The native Win32
fixture is suitable. Display mode needs the hidden-display backend and isolated
mode needs a configured child desktop. Prepare the selected backend in the
disposable guest. The runner creates both test sessions. Unexpected command
refusals, timeouts, and incorrect results fail the suite.

| Source | Windows assertion |
| --- | --- |
| `cli.sh`, `launch.sh`, `placement.sh` | Invalid mode settings preserve the previous setting. Invalid launch modes and incompatible containment or display requests return structured refusals and leave both session inventories empty. Each fixture launch reports its selected mode, why it was selected, and the required containment for that mode. Settings round-trip through both CLI sessions and preserve each app's recorded mode. |
| `multi.sh`, `concurrency.sh`, `e2e.sh` | Two live fixtures have distinct PIDs and session IDs. Each session lists only its own fixture and both can see ownership through `list --all`. Foreign PID queries for logs and windows and a foreign quit are refused in both directions. Neither fixture exits when a foreign session targets it. |
| `launch.sh`, `multi.sh`, `restart.sh`, `e2e.sh` | Graceful quit, session stop, and forced app quit remove fixtures from the inventory and end their processes. Stopping one session twice leaves the other fixture and daemon alive. With both sessions empty, auto-hide off keeps the same daemon running and auto-hide on lets the daemon exit cleanly after a session stop. |

The suite observes process exit through Windows synchronization handles.
The handles carry only wait permission and keep the checks tied to the
original processes even when Windows reuses PIDs.

The runner records daemon crash and restart recovery and visible handoff as
unexercised cases. These need a dedicated daemon lifecycle or visible desktop
test. The macOS display host PID, CoreGraphics display callbacks, Launch
Services provisional registrations, AppKit and dyld placement routes, and
legacy user-app records have no direct counterpart in this suite. Pixel and
input isolation, window placement, job cleanup after a daemon crash, and
backend fallback with one backend forcibly disabled need their own evidence.
