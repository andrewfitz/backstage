"""Safe desktop mechanism checks and offline disposable-guest evidence validation."""

import json
import re
from pathlib import Path

from support import Suite, require


def _object(value, description):
    require(isinstance(value, dict), f"{description} must be an object")
    return value


def _objects(value, description):
    require(isinstance(value, list), f"{description} must be an array")
    return [_object(item, description) for item in value]


def _pid(value):
    require(type(value) is int and value > 0, f"invalid PID: {value!r}")
    return value


def _slot(value):
    require(type(value) is int and 1 <= value <= 8, f"invalid display slot: {value!r}")
    return value


def _refused(suite, *args, session="a", reason=None):
    result = suite.command(*args, session=session, expected=None)
    body = _object(json.loads(result.stdout), f"{args[0]} refusal")
    require(result.returncode > 0 and body.get("ok") is False,
            f"{args[0]} should refuse: {body}")
    error = body.get("error")
    require(isinstance(error, str) and bool(error.strip()), f"{args[0]} lacks a refusal reason")
    if reason:
        require(reason in error.casefold(), f"{args[0]} should report {reason}: {error}")


def _listed(suite, session, pid, slot=None):
    listing = suite.json("list", session=session)
    entries = _objects(listing.get("apps"), "list apps")
    matches = [app for app in entries if app.get("pid") == pid]
    require(len(matches) == 1 and matches[0].get("session") == listing.get("session"),
            f"PID {pid} must remain managed by its original session: {listing}")
    require(isinstance(listing.get("session"), str) and bool(listing["session"]),
            f"list lacks a session identity: {listing}")
    if slot is not None:
        require(matches[0].get("display") == slot, f"PID {pid} is not on display {slot}")
    else:
        require(matches[0].get("display") is None, f"isolated PID {pid} has a display slot")
    return listing["session"]


def _inventory(suite, primary):
    daemon = _object(suite.json("status").get("daemon"), "status daemon")
    require(daemon.get("display") == primary, "the primary display changed")
    entries = {}
    for entry in _objects(daemon.get("displays", []), "managed displays"):
        slot = _slot(entry.get("display"))
        require(slot not in entries, f"duplicate managed slot {slot}")
        entries[slot] = entry
    entries.setdefault(primary, daemon)
    return entries


def _windows(suite, session, pid):
    result = suite.json("windows", "--pid", str(pid), session=session)
    require(result.get("pid") == pid, f"windows returned another PID: {result}")
    return _objects(result.get("windows"), "fixture windows")


def _has_counter(result, pid):
    return (
        result.get("pid") == pid
        and any(element.get("title") == "Counter"
                for element in _objects(result.get("elements"), "UIA elements"))
    )


def _png(suite, session, *options):
    path = suite.output / f"desktop-{suite.mode}-{session}.png"
    shot = suite.json("screenshot", *options, "-o", str(path), session=session)
    require(type(shot.get("width")) is int and shot["width"] > 0
            and type(shot.get("height")) is int and shot["height"] > 0,
            f"invalid screenshot dimensions: {shot}")
    require(path.is_file() and path.stat().st_size > 24, "fixture screenshot is absent or truncated")
    with path.open("rb") as stream:
        header = stream.read(24)
    require(header[:16] == b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"
            and int.from_bytes(header[16:20], "big") == shot["width"]
            and int.from_bytes(header[20:24], "big") == shot["height"],
            "fixture screenshot header disagrees with the CLI")
    return shot


def _move(suite, session, pid, source, destination):
    result = suite.json("move", "--pid", str(pid), "--display", str(destination), session=session)
    require(result.get("pid") == pid and result.get("display") == destination
            and result.get("from", source) == source
            and type(result.get("moved")) is int and result["moved"] > 0,
            f"fixture window did not move from {source} to {destination}: {result}")
    _listed(suite, session, pid, destination)


def _close(suite, primary, extra, pids, session, *flags):
    result = suite.json("close-display", str(extra), *flags, session=session)
    require(result.get("ok") is True and result.get("closed") is True
            and result.get("display") == extra and result.get("movedTo") == primary
            and sorted(result.get("moved", [])) == sorted(pids),
            f"close-display lost or moved unexpected apps: {result}")
    suite.eventually(lambda: set(_inventory(suite, primary)) == {primary},
                     f"display {extra} to close")


def _display(suite, first):
    pid_a = _pid(first.get("pid"))
    primary = _slot(first.get("display"))
    require(set(_inventory(suite, primary)) == {primary}, "test profile has an unexpected extra slot")
    _listed(suite, "a", pid_a, primary)
    second = suite.launch(session="b", options=("--display", "new"),
                          arguments=("--late-second-window",))
    pid_b = _pid(second.get("pid"))
    extra = _slot(second.get("display"))
    require(second.get("mode") == "display" and extra != primary and pid_b != pid_a,
            f"--display new did not create a separate display fixture: {second}")
    owner = _listed(suite, "b", pid_b, extra)
    inventory = _inventory(suite, primary)
    require(set(inventory) == {primary, extra} and inventory[extra].get("reservedBy") == owner,
            f"extra display is not reserved by its allocating session: {inventory}")

    _refused(suite, "move", "--pid", str(pid_a), "--display", str(extra), reason="reserved")
    _refused(suite, "move", "--pid", str(pid_b), "--display", str(primary))
    _refused(suite, "windows", "--pid", str(pid_b))
    _refused(suite, "close-display", str(extra), reason="reserved")
    _refused(suite, "close-display", str(primary))
    inactive = next(slot for slot in range(1, 9) if slot not in inventory)
    _refused(suite, "close-display", str(inactive))
    _refused(suite, "move", "--pid", str(pid_a), "--display", "9")
    _listed(suite, "a", pid_a, primary)
    _listed(suite, "b", pid_b, extra)
    require(set(_inventory(suite, primary)) == {primary, extra},
            "a refused operation changed the display inventory")

    def window_titles():
        return {window.get("title") for window in _windows(suite, "b", pid_b)}

    titles = {"Backstage Win32 Fixture", "Second Window"}
    suite.eventually(lambda: titles <= window_titles(), "both fixture windows to be present")
    shot = _png(suite, "b", "--full")
    require(shot.get("display") == extra and shot.get("pids") == [pid_b],
            f"full capture selected the wrong display or crossed sessions: {shot}")

    dry_run = suite.json("recover", "--dry-run")
    strays = _objects(dry_run.get("stray"), "recover --dry-run strays")
    require(dry_run.get("ok") is True
            and all(item.get("pid") not in {pid_a, pid_b} for item in strays),
            f"recover --dry-run classified managed windows as strays: {dry_run}")
    _move(suite, "b", pid_b, extra, primary)
    _move(suite, "b", pid_b, primary, extra)
    require(titles <= window_titles(), "moving the fixture lost a window")
    _close(suite, primary, extra, [pid_b], "b")
    _listed(suite, "b", pid_b, primary)
    require(titles <= window_titles(), "closing the extra display lost a window")

    third = suite.launch(session="b", options=("--display", "new"))
    pid_new = _pid(third.get("pid"))
    require(third.get("display") == extra and pid_new not in {pid_a, pid_b},
            f"the closed display slot was not reused: {third}")
    affinity = suite.launch(session="b")
    pid_affinity = _pid(affinity.get("pid"))
    require(affinity.get("display") == extra and pid_affinity not in {pid_a, pid_b, pid_new},
            f"the next launch did not follow session affinity: {affinity}")
    _close(suite, primary, extra, [pid_new, pid_affinity], "a", "--force")
    for pid in (pid_b, pid_new, pid_affinity):
        _listed(suite, "b", pid, primary)
    _listed(suite, "a", pid_a, primary)


def _isolated(suite, first):
    pid = _pid(first.get("pid"))
    require(first.get("containment") == "full" and first.get("display") is None,
            f"isolated launch must be fully contained without a display slot: {first}")
    _listed(suite, "a", pid)
    _refused(suite, "windows", "--pid", str(pid), session="b")
    _refused(suite, "move", "--pid", str(pid), "--display", "1")
    _listed(suite, "a", pid)
    suite.eventually(
        lambda: _has_counter(suite.json("tree", "--json", "--pid", str(pid)), pid),
        "isolated fixture Counter to be readable by UIA",
    )
    shot = _png(suite, "a", "--pid", str(pid))
    require(shot.get("mode", "isolated") == "isolated" and shot.get("pid", pid) == pid,
            f"capture selected another mode or PID: {shot}")


def _read_records(root, name):
    require(isinstance(name, str) and bool(name) and Path(name).name == name,
            "recorder file must be a basename")
    path = (root / name).resolve()
    require(path.parent == root, f"recorder file escapes the evidence directory: {name}")
    records = [_object(json.loads(line), name) for line in path.read_text(encoding="utf-8-sig").splitlines()]
    require(len(records) >= 2 and records[0].get("event") == "ready"
            and records[-1].get("event") == "done", f"incomplete recorder stream: {name}")
    require(all(row.get("event") not in ("ready", "done") for row in records[1:-1]),
            f"unexpected recorder boundary inside stream: {name}")
    return records[0], records[1:-1], records[-1]


def _validate_observation(root, observation):
    pid = _pid(observation.get("pid"))
    birth = observation.get("fixture_birth_100ns")
    require(type(birth) is int and birth > 0,
            "fixture_birth_100ns must contain a positive process creation FILETIME")
    nonce = observation.get("run_nonce")
    require(isinstance(nonce, str) and re.fullmatch(r"[0-9a-f]{32}", nonce),
            "run_nonce must contain 32 lowercase hexadecimal digits")
    bounds = observation.get("operation_qpc")
    require(isinstance(bounds, list) and len(bounds) == 2
            and all(type(value) is int for value in bounds) and 0 < bounds[0] < bounds[1],
            "operation_qpc must contain two increasing positive QPC values")
    output_names = observation.get("user_outputs")
    require(isinstance(output_names, list) and output_names
            and all(isinstance(name, str) and name for name in output_names),
            "observation must enumerate user outputs")
    expected = set(output_names)
    require(len(expected) == len(output_names), "user output inventory has duplicates")
    for field in ("events_exit", "pixels_exit", "control_exit"):
        require(type(observation.get(field)) is int and observation[field] == 0,
                f"{field} must report recorder success")
    ready, control, _ = _read_records(root, observation.get("control"))
    require(type(ready.get("outputs")) is int and ready["outputs"] == 1
            and any(frame.get("event") == "frame" and frame.get("output") in expected
                    and frame.get("masked") is False and frame.get("accumulated") == 1
                    and type(frame.get("pink")) is int and frame["pink"] >= 1000
                    for frame in control),
            "the pixel recorder did not detect the visible positive-control flash")
    ready, events, done = _read_records(root, observation.get("events"))
    for boundary in (ready, done):
        kind = boundary["event"]
        require(type(boundary.get("fixture_pid")) is int and boundary["fixture_pid"] == pid
                and type(boundary.get("fixture_birth_100ns")) is int
                and boundary["fixture_birth_100ns"] == birth and boundary.get("run_nonce") == nonce,
                f"event recorder {kind} does not identify this fixture and run")
        foreground_pid = boundary.get("foreground_pid")
        require(type(foreground_pid) is int and foreground_pid >= 0 and foreground_pid != pid,
                f"event recorder {kind} lacks an independent foreground PID or shows fixture foreground")
    start, end = ready.get("qpc"), done.get("qpc")
    require(type(start) is int and type(end) is int and 0 < start < bounds[0] < bounds[1] < end,
            "event recorder does not cover the entire operation")
    require(ready.get("fixture_foreground") is False, "fixture already had foreground at baseline")
    for event in events:
        kind = event.get("event")
        if kind == "foreground":
            require(event.get("run_nonce") == nonce, f"foreground event belongs to another run: {event}")
            foreground_pid = event.get("foreground_pid")
            require(event.get("fixture") is False and type(foreground_pid) is int
                    and foreground_pid >= 0 and foreground_pid != pid,
                    f"invalid foreground observation or fixture took foreground: {event}")
        elif kind == "cursor":
            require(all(event.get(field) is False
                        for field in ("position_changed", "shape_changed", "visibility_changed")),
                    f"cursor changed during the idle operation: {event}")
        else:
            require(kind in {"window_create", "window_destroy", "window_show", "window_hide", "window_move"},
                    f"unknown window recorder event: {event}")
    ready, frames, _ = _read_records(root, observation.get("pixels"))
    require(type(ready.get("outputs")) is int and ready["outputs"] == len(expected),
            "pixel recorder did not cover all user outputs")
    coverage = {name: [] for name in expected}
    for frame in frames:
        name = frame.get("output")
        stamp = frame.get("present_qpc")
        require(frame.get("event") == "frame" and name in coverage
                and type(stamp) is int and stamp > 0
                and frame.get("masked") is False and frame.get("accumulated") == 1,
                f"pixel recorder has missing or inconclusive frame coverage: {frame}")
        require(all(type(frame.get(color)) is int and frame[color] == 0
                    for color in ("pink", "green")),
                f"fixture colors were present on user output {name}: {frame}")
        coverage[name].append(stamp)
    for name, samples in coverage.items():
        require(samples and min(samples) <= bounds[0] < bounds[1] <= max(samples)
                and any(bounds[0] <= stamp <= bounds[1] for stamp in samples),
                f"user output {name} lacks frames before, during and after the operation")


def _recorded_command(record, name):
    result = _object(record.get(name), f"{name} transcript")
    require(type(result.get("exit")) is int, f"{name} transcript lacks an exit code")
    return result["exit"], _object(result.get("stdout"), f"{name} stdout")


def _validate_suspension(case):
    trigger = case.get("trigger")
    require(trigger in {"no-real-output", "display-off", "console-switch", "remote-desktop",
                        "graphics-reset", "duplicate", "backstage-only"},
            f"unsupported suspended-state trigger: {trigger!r}")
    pid = _pid(case.get("pid"))
    previous_qpc = None
    process_started = None
    main_hwnd = None
    for stage in ("before", "suspended", "resumed"):
        snapshot = _object(case.get(stage), f"{stage} snapshot")
        timestamp = snapshot.get("qpc")
        started = snapshot.get("process_creation_filetime")
        require(type(timestamp) is int and timestamp > 0
                and (previous_qpc is None or previous_qpc < timestamp),
                f"suspension snapshots are out of order at {stage}")
        require(type(started) is int and started > 0
                and (process_started is None or process_started == started),
                f"fixture process identity changed across suspension at {stage}")
        previous_qpc = timestamp
        process_started = started
        require(snapshot.get("pid") == pid, f"fixture PID changed at {stage}")
        slots = snapshot.get("attached_backstage_slots")
        require(isinstance(slots, list), f"{stage} lacks an independent display inventory")
        for slot in slots:
            _slot(slot)
        require(len(set(slots)) == len(slots),
                f"{stage} display inventory repeats a slot")
        windows = _objects(snapshot.get("windows"), f"{stage} native window snapshot")
        main = [window for window in windows if window.get("title") == "Backstage Win32 Fixture"]
        require(len(main) == 1, f"{stage} did not observe the fixture main window")
        hwnd = main[0].get("hwnd")
        require(type(hwnd) is int and hwnd > 0 and (main_hwnd is None or main_hwnd == hwnd),
                f"fixture main HWND changed at {stage}")
        main_hwnd = hwnd
        for window in windows:
            require(type(window.get("visible")) is bool and window.get("on_user_output") is False,
                    f"{stage} fixture window is unobserved or on a user output: {window}")
        exit_code, tree = _recorded_command(snapshot, "tree")
        require(exit_code == 0 and _has_counter(tree, pid), f"UIA did not survive at {stage}")
        exit_code, shot = _recorded_command(snapshot, "screenshot")
        if stage == "suspended":
            require(not slots and not any(window["visible"] for window in windows),
                    "suspended display slots remain attached or fixture windows remain visible")
            require(exit_code > 0 and shot.get("ok") is False and shot.get("needs") == "display",
                    f"suspended screenshot lacks the display prerequisite: {shot}")
            exit_code, click = _recorded_command(snapshot, "coordinate_refusal")
            require(exit_code > 0 and click.get("ok") is False and click.get("needs") == "display",
                    f"suspended coordinate command lacks the display prerequisite: {click}")
        else:
            require(bool(slots) and main[0].get("visible") is True
                    and main[0].get("display") in slots,
                    f"{stage} fixture main window was not visible on a managed display")
            require(exit_code == 0 and type(shot.get("width")) is int and shot["width"] > 0
                    and type(shot.get("height")) is int and shot["height"] > 0,
                    f"{stage} screenshot did not succeed: {shot}")
        require(snapshot.get("fixture_foreground") is False,
                f"fixture held foreground at {stage}")


def _evidence(suite):
    evidence = getattr(suite, "evidence", None)
    if evidence is None:
        suite.skip_case("desktop non-interference", "independent disposable-guest recorder evidence was not supplied")
        if suite.mode == "display":
            suite.skip_case("suspended display", "disposable-guest suspension snapshots were not supplied")
        return
    root = evidence.resolve()
    name = f"desktop-{suite.mode}.json"
    bundle = (root / name).resolve()
    require(bundle.parent == root, f"desktop evidence escapes its directory: {name}")
    record = _object(json.loads(bundle.read_text(encoding="utf-8-sig")), name)
    require(type(record.get("version")) is int and record["version"] == 1
            and record.get("mode") == suite.mode,
            f"invalid desktop evidence version or mode: {name}")
    _validate_observation(root, _object(record.get("non_interference"), "non-interference observations"))
    if suite.mode == "display":
        cases = _objects(record.get("suspensions"), "suspensions")
        require(bool(cases), "strict display evidence requires at least one suspension case")
        for case in cases:
            _validate_suspension(case)


def run(suite: Suite) -> None:
    """Exercise the selected desktop mechanism with runner-owned fixtures."""
    require(suite.mode in {"display", "isolated"}, f"unsupported suite mode: {suite.mode}")
    first = suite.launch()
    require(first.get("mode") == suite.mode, f"wrong launch mode: {first}")
    if suite.mode == "display":
        _display(suite, first)
    else:
        _isolated(suite, first)
    _evidence(suite)
