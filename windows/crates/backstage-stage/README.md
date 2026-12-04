# Isolated stage application operations

The stage owns executable jobs inside a verified Windows child session. It
starts native executables directly with the child's user environment and the
requested overrides. Each process is assigned to a kill-on-close job before
it runs. Window enumeration, UI Automation queries and quit use that job's
live ownership. Addressed requests carry the agent session and the root
process ID and creation time.

The installed console daemon creates a one-use `StageListener::bind` for
the verified viewer child ID and exact WTS logon FILETIME. The call takes a
live viewer-ownership callback, which remains part of the pipe's authority
after the connection opens. The trusted child starter invokes the installed
`backstage-stage.exe --await-invitation <run-id>` in that child. Transfer
its exact retained startup process handle to `StageListener::accept`.
The run ID locates a private, local named pipe. No pending file or
independently usable credential is created.

Both ends check the kernel pipe peer PID and session, pin the process,
check the same unrestricted medium-integrity user, and hold the exact
installed images open. Backstage verifies the machine-protected Program
Files installation directory and rejects reparse or writable image files.
The parent matches the pipe to the retained dispatched process before it
sends a grant. The child checks the grant against both process IDs and
creation times and its exact child logon. The grant expires in 3.5 seconds
and one connection consumes the listener. The stage checks its own interactive desktop before acknowledging
the grant. Outside an authenticated child the executable exits without
starting applications.

The authenticated exchange uses Backstage's existing 1 MiB framing with
bounded frame reads and writes. Idle polls retain managed jobs while the
verified parent remains alive and owns the child. Closing the connection
or losing custody drops the stage and terminates its remaining jobs.
Each operation frame carries a `Request` and receives a
`Result<serde_json::Value, BackendError>`.

Stage protocol version 4 lets the authenticated parent cancel its one
in-flight read-only query. The control frame carries no app identity and
has no reply of its own. The parent drains the query reply before forwarding
another command. A cancellation arriving after the query reply is
discarded at the next request boundary. Both peers must support version 4.

The requests are launch, list, windows, quit, screenshot and query. Query
supports tree, find and wait. The daemon must authenticate the requesting agent and choose
the corresponding owner before forwarding a frame. The stage independently
checks that an addressed app belongs to that owner before listing its windows,
querying accessibility or sending quit.

The daemon's `run_with_stage` startup accepts the authenticated parent
connection while it holds the default home's daemon lock. It reports
availability through status and doctor and routes launch, window enumeration,
quit, read-only accessibility, and qualified owned-window capture requests.
The daemon and stage each verify ownership for addressed operations.

The packaged tray does not yet supply the verified viewer child dispatch
and handoff, so its startup reports isolated mode unavailable. The E5 paint
protocol is separate from this interface.

## Native startup validation

For a successful startup control, dispatch the installed stage with the
listener's run ID and retain the returned process handle. Repeat with a
second installed stage attempting the same invitation first in the same
child. Pass only the dispatched handle to `accept`. The raced listener
must close without delivering a grant or starting applications. Repeat
with the dispatched process exiting before accept and with a stage created
before the invitation. Use a fresh listener for each attempt. An
administrator-controlled test install should also confirm refusal of a
reparse installation directory, a reparse executable, and an executable
whose ACL gives a standard user write access.

## Owned-window capture qualification

The default listener grant leaves capture disabled. The daemon can use
`with_qualified_owned_window_capture` after a native WGC proof covers the
exact child mode. Its live custody callback must revoke the connection if
the qualified conditions change. The screenshot command accepts a single
agent-owned app and its display-independent window selector. It checks the
live job's HWND, PID and creation time before capture and publication. The
shared WGC path also verifies physical geometry and rejects embedded
foreign-process windows.

Use a changing marker in a managed Win32 fixture inside the verified child.
Capture the exact window with a separate foreign window overlapping it, in
each viewer visibility state proposed for release. Repeat at 100% and 200%
scaling. Check the expected marker, zero foreign-marker pixels, and the
reported physical bounds and origin. Try selecting the foreign window ID
and embed a foreign-process child HWND in the owned window. Both captures
must return an error and leave no new file. Revoke custody during acquisition
and repeat the no-file check.

## Real input qualification

Add a disposable text sink to the managed child fixture and independent
text sinks in an unowned child window and the parent console. In the clean
case, require an exclusive viewer input lease and exact HWND, PID and
creation-time checks. Send a single known marker and require exactly one
receipt in the managed sink and zero receipts in the other two sinks.

Repeat with the viewer becoming interactive, an unowned child taking focus
between the initial foreground check and dispatch, and the child locking or
disconnecting. Arrange each transition independently and record each sink's
receipt throughout. Require refusal or cancellation and zero marker receipts
in either foreign sink. Restore the original child and repeat the clean case.
Foreground snapshots before and after dispatch cannot independently prove
which window received queued system input. The E5 paint and custody probes do
not provide the exclusive input lease needed to enable a real-input route.
