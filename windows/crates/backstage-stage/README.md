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
after the connection opens. The child starter invokes the installed
`backstage-stage.exe --await-invitation <run-id>` in that child. The run ID
is only a locator for a private, local named pipe. No pending file or
independently usable credential is created.

Both ends check the kernel pipe peer PID and session, pin the process,
check the same unrestricted medium-integrity user and expect the installed
Backstage image under Program Files. The parent rechecks its WTS custody.
The child confirms the grant's parent process creation time and exact child
logon. The grant expires in 3.5 seconds and one connection consumes the
listener. The stage checks its own interactive desktop before acknowledging
the grant. Outside an authenticated child the executable exits without
starting applications.

The authenticated exchange uses Backstage's existing 1 MiB framing with
bounded frame reads and writes. Idle polls retain managed jobs while the
verified parent remains alive and owns the child. Closing the connection
or losing custody drops the stage and terminates its remaining jobs.
Each operation frame carries a `Request` and receives a
`Result<serde_json::Value, BackendError>`.

The requests are launch, list, windows, quit and query. Query supports tree,
find and wait. The daemon must authenticate the requesting agent and choose
the corresponding owner before forwarding a frame. The stage independently
checks that an addressed app belongs to that owner before listing its windows,
querying accessibility or sending quit.

The installed viewer and daemon must connect the startup route to the verified
Windows child session. The E5 paint protocol is separate from this interface.
The packaged backend presently continues to report isolated mode unavailable.
