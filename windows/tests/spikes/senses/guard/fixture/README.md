# E8 cooperative activation fixture

Build in an EWDK shell for the guest's native Windows architecture. From this
directory:

```powershell
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --locked
Copy-Item target/debug/deps/backstage_fixture_hook.dll target/debug/backstage_fixture_hook.dll
```

Use `e8-launch.exe` for all three phases. Stage it alongside
`e8-fixture.exe` and `backstage_fixture_hook.dll` from the same build. Run in
the active console on the authorized guest's WinSta0\Default input desktop
with an unelevated medium-integrity token, the test key sink and an existing secondary test output. Choose X/Y in desktop
coordinates so a 360 × 180 window fits entirely within that output.

Start the launcher with piped stdin, stdout, and stderr. A controller can use
this Python invocation on Windows:

```python
from subprocess import CREATE_NO_WINDOW, PIPE, Popen

fixture = Popen(
    [r"target\debug\e8-launch.exe",
     "--run-nonce", nonce, "--mode", mode, "--x", str(x), "--y", str(y)],
    stdin=PIPE, stdout=PIPE, stderr=PIPE, text=True, encoding="utf-8",
    creationflags=CREATE_NO_WINDOW,
)
```

The launcher verifies the native sibling image in a suspended process and
owns its lifetime through a kill-on-close job. In guarded mode it passes the
cooperative hook's two private pipe handles, sends a capability bound to
the process PID, creation time, architecture, and exact secondary monitor
bounds, and checks the correlated `Ready` acknowledgment. The hook stays
active through completion. Controls open the same fixture window without the
hook. The original cooperative hook example retains its usual behavior.

Drain stdout as live JSONL, retain stderr separately, and wait for `ready`
before sending stimuli. Confirm the owned sink is foreground using the
independent event recorder. Use a fresh fixture process in each phase.

- `baseline` is idle during the hardware stream. Issue no attempt commands.
- `unguarded` and `guarded` accept the same commands `attempt 1`,
  `attempt 2`, and so on, each on its own flushed line. Write multiple commands
  interleaved with the hardware stream and trace their IDs and times separately
  from the fixture log. Each command calls `SetForegroundWindow` on the
  fixture's own root window once. Check the independent foreground events and
  fixture log for the result.
- After the last key-up, let the independent event recorder finish while the
  fixture is still alive. Then write `done` and flush. Keep reading through
  `done` and check the launcher exit code. A missing
  `done` or nonzero exit invalidates the phase.

The fixture reports an OS foreground request result, which can be denied by
Windows even in the unguarded phase. If the independent recorder never observes
the unguarded fixture taking foreground during the hardware stream, the
control is inconclusive. Use the same hardware stream and attempt cadence in
both contention phases.

Every row carries a run nonce, mode, fixture PID, Windows process creation
time in 100 ns intervals, the hex fixture HWND, QPC tick, and tick frequency.
The `ready` and `done` rows report whether cooperative placement is active.
Each `activation_attempt` row includes the command ID, the QPC interval around
the native call and immediate foreground observation, `action: "activate"`,
`native_dispatch: true`, the Boolean API return in `native_result`,
`status: "accepted"` or `"denied"`, and the immediate
`fixture_foreground` Boolean. The independent recorder establishes actual
foreground transitions.

Only keyboard messages delivered to the fixture's own window populate its
evidence. Each `key_edge` row identifies a down or up without recording key
codes. The `done` row carries the fixture's exact accumulated character text,
its key-down and key-up counts, and its completed attempt count. The fixture
records only the E8 alphabet (`asdfjkl`). A character outside that alphabet
fails the trial without logging the character. The fixture accepts up to
200 characters and 400 key edges per run. An empty fixture is reported as `"text":""` with both counts zero.
