# Windows launch probes

Run in the unlocked console session of a disposable Windows 11 build 26100 or newer guest.
Use a non-elevated terminal, a working Backstage display backend, and a fresh topology with
only the guest's user-facing outputs attached. Build the product and native probe binaries
from the checkout in an EWDK environment configured for the guest architecture.

Supply the Windows computer name and MachineGuid recorded during provisioning and the
designated NIC MAC from that guest's UTM configuration. A disk clone can share its name and
MachineGuid with the original VM. The distinct UTM NIC MAC disambiguates them. Use the
recorded values from the intended guest's setup when invoking the live runner.

```powershell
$target = 'aarch64-pc-windows-msvc' # Use x86_64-pc-windows-msvc on x64
$probe = 'windows\tests\spikes\launch'
cargo build --locked --manifest-path "$probe\Cargo.toml" --target $target
windows\tests\recorders\build.cmd
$cli = "windows\target\$target\debug\backstage.exe"
$native = "$probe\target\$target\debug"
$guest = @('--expected-computer-name', 'GUEST-NAME', '--expected-machine-guid', 'GUEST-GUID',
           '--expected-mac-address', 'GUEST-MAC')
python "$probe\run.py" e9 $cli --native-dir $native --disposable-guest @guest
python "$probe\run.py" e10 $cli --native-dir $native --disposable-guest @guest
```

E9 accepts `--race-output DISPLAYn` to choose where the fixture requests placement. Run it
again for each user output you want the fixture to target. Each run watches all user outputs.
Keep guest interactions idle during recording. E10 prompts for observations from the guest's
taskbar and Alt-Tab switcher. Identify each fixture by the caption printed in the prompt and
dismiss Alt-Tab with Esc. If the taskbar uses grouped or icon-only buttons, inspect the
fixture's preview caption.

Each run has a new Backstage home, agent session, and copy of the fixture executable. The
runner stops only the daemon belonging to that home and waits for its tracked fixture PIDs to
exit. Direct controls run from their own process handles. The E10 helper verifies the process
creation time and executable path, the HWND's owner, its class, and its run-specific caption
before acting on that window. It validates a single fixture HWND at a time.

Evidence goes to a fresh directory under `windows/test-results/launch`. `result.json` records
the outcome. `run/commands.jsonl` contains the Backstage requests and replies. E9 also keeps
DXGI and WinEvent JSONL streams and the fixture's timestamped records. E10 keeps the
operator's observations and native API results. Exit code 0 indicates an E9 threshold pass
or a completed E10 observation, 1 indicates a failed check or harness error, 3 indicates
inconclusive evidence, and 130 indicates interruption.

- [E9 launch visibility](../../../docs/spikes/E9.md)
- [E10 taskbar and Alt-Tab visibility](../../../docs/spikes/E10.md)

## Phase 2d launch ownership and caller environment

Use the same binaries and pinned disposable-guest arguments. The probe starts
the sibling `backstage-tray.exe` against a fresh alternate home with the tray
disabled. It checks the authenticated home and daemon PID and proceeds only
when the production display backend reports that it is available and not
suspended. An unavailable backend returns exit 3 before any fixture launch or
user-output observation.

```powershell
python "$probe\run.py" phase2 $cli --native-dir $native --disposable-guest @guest
```

The runner submits a fictional packaged identifier and a private copy of the
fixture named `chrome.exe`. It checks the target-specific refusals, empty
registry, absence of launch logs and absence of the alias's fixture receipt.
No installed package, real browser or arbitrary executable is selected.

The runner launches two fresh copies of the document fixture on one hidden
slot. It binds each fixture's receipt and wait handle to the PID, creation time,
executable, session and slot recorded in the alternate registry. One launch
sends a generated caller-only API key to the CLI environment. Its fixture
reports the key's absence and the presence of the separate explicit `--env`
control. The checker searches the alternate state, product launch logs and
daemon stdout and stderr for UTF-8 and UTF-16LE copies of the sentinel.
Fixture receipts contain only booleans for the environment checks.

`show` moves one test document window onto the guest's original primary
desktop. The fixture samples its own HWND, monitor, in-memory unsaved edit and
unchanged on-disk document before handoff, after handoff and after the original
daemon crashes. The runner terminates only the daemon it started, through its
original Windows process handle. It checks that the managed fixture exits,
the handed-off fixture survives with the same unsaved edit and window, and a
new daemon can open the same home and leave neither fixture in its inventory.
Cleanup closes surviving fixtures through their private stop markers and
removes only the alternate home's verified task.

These samples cover placement at handoff and survival after the crash. Use
[E9](../../../docs/spikes/E9.md) for continuous pixel-recorder launch exposure.
This run deliberately displays its own handed-off document in the guest.
Keep the dedicated console free of other trials during the run.

## E13 fixture matrix

Once WS5 supplies the hook loader, run a row with the local fixture builds for both
selected targets. The runner uses only the fixture executables under this package's
`target` directory and copies them inside this checkout for dev-build eligibility.
E13 uses a strict display launch and applies the zero-marker requirement to every window.

| Native guest | Parent and child fixture ABIs |
| --- | --- |
| x64 | x64, x86 |
| ARM64 | ARM64, ARM64EC, x64, x86 |

Run every ordered pair on each guest, including matching ABIs. Build
`backstage-launch-fixture` for the selected targets with EWDK and Rust, using the target
names in `e13.py`. The following command selects an ARM64 parent and x64 child.

```powershell
python "$probe\run.py" e13 $cli --parent-abi arm64 --child-abi x64 --disposable-guest @guest
```

`result.json` carries the parent and child PIDs, creation times, and QPC before
their first window requests. A WS5 run also needs the real acknowledgments from the
product hook for both process identities, with QPC values preceding those window
requests. This runner reports inconclusive when the fixture checks succeed and that
acknowledgment evidence still needs to be correlated.
