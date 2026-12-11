# Backstage conformance

Use Python 3.10 or later and install `requirements.txt`. Point the runner at a
Backstage CLI built from this checkout:

```sh
python3 -m pip install -r conformance/requirements.txt
python3 conformance/run.py .build/release/backstage
```

On Windows, pass the path to `backstage.exe`. The runner defaults to the host
platform. Use `--platform` when testing a cross-platform build or shim. The
offline suite checks exact CLI refusals, help and version output, session derivation,
hook classification and protocol replies, install and uninstall in a temporary
profile, and skill generation. Use repeated
`--group cli|session|inventory|hooks|profile|skill`
to run specific groups. The offline runner uses a fresh `BACKSTAGE_HOME` and checks
that the CLI did not start a daemon. Hooks receive shell command text as stdin data.
The inventory group exercises the native status and list entry points. The
session group exercises the same resolver against process snapshots on either host.

Run live checks with an interactive fixture and access to the selected backend.
The runner launches and quits the fixture through a temporary Backstage home and
session. This creates a real hidden display in display mode and can change the
machine's display configuration, so use the dedicated test environment:

```powershell
python conformance/run.py path/to/backstage.exe --suite live --mode display --fixture path/to/Fixture.exe
python conformance/run.py path/to/backstage.exe --suite live --mode isolated --fixture path/to/Fixture.exe
```

The Windows fixtures use `Increment`, a counter beginning at `Counter: 0`, an
editable field named `Text`, and the menu item `Fixture > Open Second Window`.
Use `--fixture-target` with an installed packaged fixture's AppUserModelID in
isolated mode. Use the CLI and `backstage-tray.exe` from the same directory.
Windows live runs verify that the temporary home is unoccupied before launch.
Cleanup stops the daemon for that home, waits for task registration to finish,
and removes its verified scheduled task before deleting the home. A preflight
or cleanup failure leaves the work directory at the path printed by the runner.

Mac display cases use the fixture from `tests/TestApp.swift`, whose menu
increments the counter. Use `--button`, `--counter`, `--field`, or `--menu`
to select different labels. Pass fixture arguments with repeated `--fixture-arg`.

The live walk checks per-session ownership, window and element introspection,
accessibility and coordinate input, screenshot dimensions and menu actions.
Display, input, pixel, audio, and OS-level isolation checks belong to the
platform mechanism suites. Run those suites on the fixture and backend alongside
the live walk.
