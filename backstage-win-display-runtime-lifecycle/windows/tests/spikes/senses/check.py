"""Check E6 and E7 probe output against the existing independent recorders."""
import argparse
import json
import re
from pathlib import Path


def require(condition, message):
    if not condition:
        raise ValueError(message)


def records(path):
    data = path.read_bytes()
    encoding = "utf-16" if data.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8-sig"
    rows = [json.loads(line) for line in data.decode(encoding).splitlines() if line.strip()]
    require(rows and all(isinstance(row, dict) for row in rows), f"invalid trace in {path}")
    return rows


def single(rows, event):
    selected = [row for row in rows if row.get("event") == event]
    require(len(selected) == 1, f"expected one {event} record")
    return selected[0]


def complete_recorder(rows):
    require(rows[0] is single(rows, "ready"), "recorder did not start with ready")
    require(rows[-1] is single(rows, "done"), "recorder did not end with done")


def check_capture(baseline, covered, pixels, output):
    uncovered = records(baseline)
    overlapped = records(covered)
    baseline_setup = single(uncovered, "ready")
    covered_setup = single(overlapped, "ready")
    first = single(uncovered, "capture-result")
    second = single(overlapped, "capture-result")
    require(first["scenario"] == "uncovered" and second["scenario"] == "covered", "wrong capture cases")
    for field in ("title", "source", "dpi"):
        require(baseline_setup[field] == covered_setup[field], f"baseline and covered differ in {field}")
    require(first["source"] == second["source"] == baseline_setup["source"], "unmatched capture source")
    require(all(row.get("stimulus", "static") == "static" for row in (baseline_setup, covered_setup, first, second)),
            "overlap qualification requires static fixture captures")
    swatch = single(overlapped, "overlap-confirmed")
    require(overlapped.index(covered_setup) < overlapped.index(swatch) < overlapped.index(second), "overlap outside capture case")
    for result in (first, second):
        require(result["verdict"] == "correct-and-clean", "window capture did not prove a clean fixture image")
        require(result["reading"]["fixturePixels"] >= 100, "fixture colour absent")
        require(result["reading"]["foreignPixels"] == 0, "foreign colour entered capture")
        if result["source"] == "wgc":
            require(
                result["reading"]["frame100ns"] >= result["reading"]["captureStarted100ns"],
                "WGC supplied a frame older than the new capture session",
            )
    for field in ("width", "height", "fixturePixels"):
        require(first["reading"][field] == second["reading"][field], f"overlap changed the fixture's {field}")

    trace = records(pixels)
    complete_recorder(trace)
    frames = [row for row in trace if row.get("event") == "frame" and row.get("output") == output]
    require(frames and all(row.get("masked") is False for row in frames), "selected output has gaps or masked frames")
    positive = [row for row in frames if row["pink"] >= first["reading"]["fixturePixels"]]
    expected_green = swatch["swatchWidth"] * swatch["swatchHeight"]
    require(expected_green >= 100, "invalid foreign swatch dimensions")
    require(any(
        row["green"] >= expected_green * 0.9
        and any(control["present_qpc"] < row["present_qpc"] for control in positive)
        for row in frames
    ), "no independent frame showed the foreign swatch after the uncovered fixture")


def foreground_diagnostic(probe_rows, foreground, *, tick_field, pid_field):
    """Attribute a WinEvent using its uptime timestamp, not its delivery time."""
    tick = foreground.get(tick_field)
    if type(tick) is not int:
        return ""
    phases = [
        (row["tick64Ms"], row["phase"])
        for row in probe_rows
        if row.get("event") == "input-phase"
        and type(row.get("tick64Ms")) is int and isinstance(row.get("phase"), str)
    ]
    at_boundary = [phase for when, phase in phases if when == tick]
    if at_boundary:
        location = "shares an uptime tick with " + ", ".join(at_boundary)
    else:
        before = [phase for when, phase in phases if when < tick]
        after = [phase for when, phase in phases if when > tick]
        location = " between " + (before[-1] if before else "trace start")
        location += " and " + (after[0] if after else "trace end")
    return f" (foreground PID {foreground.get(pid_field)}, uptime {tick} ms, {location.strip()})"


def check_input(probe, events):
    rows = records(probe)
    if any(row.get("event") == "foreground-violation" for row in rows):
        foreground = next((row for row in rows if row.get("event") == "foreground-callback"), {})
        detail = foreground_diagnostic(rows, foreground, tick_field="eventTick64Ms", pid_field="windowPid")
        raise ValueError("probe saw a foreground or cursor violation" + detail)
    start = single(rows, "ready")
    result = single(rows, "input-result")
    require(rows.index(start) < rows.index(result), "input result precedes setup")
    for field in ("operation", "activation"):
        require(start[field] == result[field], f"input setup and outcome differ in {field}")
    require(result["outcome"] == "observed", "fixture did not confirm input delivery")
    require(result["expected"] == result["observed"], "unexpected fixture state")
    observation = result["observation"]
    require(observation["foregroundEvents"] == 0, "probe saw a foreground change")
    require(observation["foregroundStillControl"] is True, "foreground did not stay on the control")
    require(observation["cursorAtInitialPosition"] is True, "cursor moved")
    trace = records(events)
    complete_recorder(trace)
    recorder_start, recorder_end = trace[0], trace[-1]
    binding = ("fixturePid", "fixtureBirth100ns", "runNonce")
    recorder_binding = ("fixture_pid", "fixture_birth_100ns", "run_nonce")
    require(all(field in row for row in (recorder_start, recorder_end) for field in (*recorder_binding, "qpc")),
            "recorder trace lacks bound fixture identity or QPC timestamps")
    pid, birth, nonce = [start[field] for field in binding]
    require(type(pid) is int and 0 < pid <= 0xffffffff, "invalid probe fixture PID")
    require(type(birth) is int and birth > 0, "invalid probe fixture creation time")
    require(isinstance(nonce, str) and re.fullmatch(r"[0-9a-f]{32}", nonce), "invalid probe run nonce")
    for probe_field, recorder_field in zip(binding, recorder_binding, strict=True):
        expected = start[probe_field]
        observed = (result[probe_field], recorder_start[recorder_field], recorder_end[recorder_field])
        require(all(type(value) is type(expected) and value == expected for value in observed),
                f"probe and recorder do not agree on {probe_field}")

    bounds = (start["readyQpc"], recorder_start["qpc"], result["actionStartQpc"],
              result["actionEndQpc"], recorder_end["qpc"])
    require(all(type(ticks) is int and ticks > 0 for ticks in bounds), "invalid QPC evidence")
    published, recorded_from, action_start, action_end, recorded_through = bounds
    require(published <= recorded_from <= action_start < action_end <= recorded_through,
            "recorder did not observe the entire input action on the probe's QPC clock")

    require(trace[0]["fixture_foreground"] is False, "fixture was foreground when recording began")
    for row in trace:
        if row.get("event") in {"foreground", "cursor"}:
            detail = foreground_diagnostic(rows, row, tick_field="event_tick64_ms", pid_field="foreground_pid")
            raise ValueError("recorder saw a foreground or cursor change" + detail)

    if "foregroundControl" in start:
        control = start["foregroundControl"]
        require(type(control) is int and control > 0, "invalid probe foreground control HWND")
        for boundary in (recorder_start, recorder_end):
            foreground = boundary.get("foreground_window", "")
            require(isinstance(foreground, str) and re.fullmatch(r"(?:0[xX])?[0-9a-fA-F]+", foreground)
                    and int(foreground, 16) == control,
                    "recorder did not see the probe's foreground control at both boundaries")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    capture = commands.add_parser("capture")
    for argument in ("baseline", "covered", "pixels"):
        capture.add_argument(argument, type=Path)
    capture.add_argument("output")
    input_check = commands.add_parser("input")
    input_check.add_argument("probe", type=Path)
    input_check.add_argument("events", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "capture":
            check_capture(args.baseline, args.covered, args.pixels, args.output)
        else:
            check_input(args.probe, args.events)
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.exit(1, f"Senses evidence failed: {error}\n")
    print(f"{args.command} evidence passed")


if __name__ == "__main__":
    main()
