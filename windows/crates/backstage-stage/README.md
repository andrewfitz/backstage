# Isolated stage application operations

The stage owns executable jobs inside a verified Windows child session. It
starts native executables directly with the child's user environment and the
requested overrides. Each process is assigned to a kill-on-close job before
it runs. Window enumeration, UI Automation queries and quit use that job's
live ownership. Addressed requests carry the agent session and the root
process ID and creation time.

The child starter constructs `Stage::new` after verifying the protected
parent peer and its ownership of the child. Pass the child WTS session ID,
the exact logon FILETIME and a callback that rechecks the parent and
connection. The stage verifies its own session, WTS logon, nonprivileged
token and interactive desktop. Run `Stage::serve` on that private transport
with bounded I/O and cancellation, and close it when custody ends.
`serve` uses Backstage's existing 1 MiB framing. Each frame contains one
`Request`, with a reply encoded as `Result<serde_json::Value, BackendError>`.
Closing the connection drops the stage and terminates its remaining jobs.

The requests are launch, list, windows, quit and query. Query supports tree,
find and wait. The daemon must authenticate the requesting agent and choose
the corresponding owner before forwarding a frame. The stage independently
checks that an addressed app belongs to that owner before listing its windows,
querying accessibility or sending quit.

The production child starter and daemon transport depend on the Windows
child-session proof. The E5 paint protocol is separate from this interface.
The packaged backend presently continues to report isolated mode unavailable.
