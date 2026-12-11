"""Measure tier 2 window exposure on the VM's user-facing display outputs."""

from __future__ import annotations

import time
from contextlib import ExitStack
from itertools import pairwise

from probe_support import (
    Recorder,
    call,
    fixture_record,
    gate,
    process,
    qpc_frequency,
    require,
)

MARKER_PIXELS = 256
ROLES = ("splash", "late", "owned", "child")


def display_outputs(pixel_recorder):
    outputs = {}
    for row in call((pixel_recorder, "--list")).splitlines():
        name, coordinates = row.split()
        rect = tuple(map(int, coordinates.split(",")))
        require(len(rect) == 4 and rect[2] > rect[0] and rect[3] > rect[1]
                and name not in outputs, f"unexpected pixel recorder display: {row}")
        outputs[name] = rect
    require(outputs, "the guest has no attached DXGI output")
    return outputs


def positions(rect):
    left, top, right, bottom = rect
    require(right - left >= 400 and bottom - top >= 240, "fixture output is too small")
    return left + 40, top + 40


def control(suite, recorder, stage, name, rect):
    records = suite.output / f"control-{stage}-{name}"
    records.mkdir()
    args = (suite.image("control"), "--disposable-guest", "control", records, *positions(rect))
    with process(args, records / "fixture.stdout") as child:
        fixture_record(records, "control", "ready", child.pid)
        gate(records, "control-start")
        before = fixture_record(records, "control", "before", child.pid)
        shown = fixture_record(records, "control", "shown", child.pid)
        require(shown["visible"], "the control did not create a visible window")
        marked = recorder.await_activity(
            lambda rows: next((row for row in rows if row.get("output") == name
                               and row["present_qpc"] >= before["qpc"] and marked_frame(row)), None),
            f"visible pixel control on {name}",
        )
        gate(records, "control-stop")
        ended = fixture_record(records, "control", "ended", child.pid)
        require(child.wait(timeout=5) == 0, "pixel control exited unsuccessfully")
        cleared = recorder.await_activity(
            lambda rows: next((row for row in rows if row.get("output") == name
                               and row["present_qpc"] > marked["present_qpc"]
                               and not marked_frame(row)), None),
            f"cleared pixel control on {name}",
        )
    return {"before": before["qpc"], "marked": marked, "ended": ended["qpc"], "clear": cleared}


def marked_frame(row):
    return row["pink"] >= MARKER_PIXELS


def valid_frame(row):
    return row["accumulated"] == 1 and not row["masked"]


def encloses(outer, inner):
    return (outer[0] <= inner[0] < inner[2] <= outer[2]
            and outer[1] <= inner[1] < inner[3] <= outer[3])


def window_events(rows, observation):
    before = observation["before"]["tick64_ms"]
    ended = observation["ended"]["tick64_ms"]
    hwnd = observation["shown"]["hwnd"]
    return [row for row in rows if row.get("window") and int(row["window"], 16) == hwnd
            and (row["tick32_ms"] - before) % (1 << 32) <= ended - before]


def output_measurement(rows, before, limit, frequency):
    window = []
    gaps = []
    for row in rows:
        present = row["present_qpc"]
        # A suspect acquisition can hide updates since the previous present.
        # The first present at or after the limit may still span this stage.
        if present >= before and not valid_frame(row):
            gaps.append(present)
        if present >= limit:
            break
        if present >= before:
            window.append(row)
    positives = [row for row in window if marked_frame(row)]
    intervals = []
    first = last = None
    for row in window:
        if marked_frame(row):
            if first is None:
                first = row["present_qpc"]
            last = row["present_qpc"]
        elif first is not None:
            intervals.append((first, last, row["present_qpc"]))
            first = last = None
    if first is not None:
        intervals.append((first, last, None))
    bounded = not gaps and all(clear is not None for _, _, clear in intervals)
    exposure = sum((clear - start) * 1000 / frequency for start, _, clear in intervals
                   if clear is not None) if bounded else None
    lower_bound = 0
    continuous_start = None
    for row in window:
        if not valid_frame(row) or not marked_frame(row):
            continuous_start = None
            continue
        if continuous_start is None:
            continuous_start = row["present_qpc"]
        lower_bound = max(lower_bound, (row["present_qpc"] - continuous_start) * 1000 / frequency)
    return {
        "positiveFrames": len(positives), "exposureMs": exposure,
        "longestObservedSpanMs": lower_bound,
        "intervalsQpc": intervals, "maskedOrAccumulatedQpc": gaps,
    }


def measure(suite, pixel, events, race_output, *, child_fixture=None, hooked=False):
    physical = display_outputs(pixel)
    if race_output is None:
        race_output = next(iter(physical))
    require(race_output in physical, f"{race_output} is not in the original output inventory")
    warmup = suite.output / "warmup"
    warmup.mkdir()
    launch = suite.launch_fixture(suite.image("warmup"), "idle", warmup)
    fixture_record(warmup, "idle", "shown", launch["pid"])
    attached = display_outputs(pixel)
    added = set(attached) - set(physical)
    require(len(added) == 1 and all(attached.get(name) == rect for name, rect in physical.items()),
            f"expected one additional Backstage display and stable user outputs: {physical}, {attached}")
    hidden = attached[added.pop()]
    require(all(hidden[2] <= rect[0] or rect[2] <= hidden[0] or hidden[3] <= rect[1]
                or rect[3] <= hidden[1] for rect in physical.values()),
            "the Backstage output overlaps a user output")
    records = suite.output / "races"
    records.mkdir()
    child_image = suite.image("child", child_fixture)
    root = suite.launch_fixture(
        suite.image("root"), "races", records, *positions(physical[race_output]), *positions(hidden), child_image,
        options=("--display", str(launch["display"])), hooked=hooked,
    )
    require(root["display"] == launch["display"], "fixture launch selected another display")
    with ExitStack() as stack:
        pixels = Recorder(stack, pixel, suite.output / "pixels.jsonl", 30, *physical)
        before_controls = {name: control(suite, pixels, "before", name, rect)
                           for name, rect in physical.items()}
        root_events = Recorder(stack, events, suite.output / "events-root.jsonl", 15, root["pid"])
        child_events = None
        observations = {}
        for role in ROLES:
            if role == "child":
                gate(records, "child-spawn")
            ready = fixture_record(records, role, "ready", None if role == "child" else root["pid"])
            pid = ready["pid"]
            if role == "child":
                require(pid != root["pid"], "child did not run in a separate process")
                child_events = Recorder(stack, events, suite.output / "events-child.jsonl", 15, pid)
            gate(records, f"{role}-start")
            before = fixture_record(records, role, "before", pid)
            shown = fixture_record(records, role, "shown", pid)
            # Leave each window up so a persistent leak can cross the plan's 50 ms limit.
            time.sleep(0.35)
            gate(records, f"{role}-stop")
            settled = fixture_record(records, role, "settled", pid)
            ended = fixture_record(records, role, "ended", pid)
            observations[role] = {"before": before, "shown": shown, "settled": settled, "ended": ended}
        after_controls = {name: control(suite, pixels, "after", name, rect)
                          for name, rect in physical.items()}
        event_rows = {"root": root_events.finish(), "child": child_events.finish()}
        pixel_rows = pixels.finish()
        gate(records, "stop")
    require(display_outputs(pixel) == attached, "output topology changed during the experiment")
    frequency = qpc_frequency()
    summaries = {}
    for index, role in enumerate(ROLES):
        observation = observations[role]
        source = role if role == "child" else "root"
        lifecycle = window_events(event_rows[source], observation)
        event_names = {row["event"] for row in lifecycle}
        valid_events = {"window_create", "window_show", "window_destroy"} <= event_names
        placed = observation["settled"]["visible"] and encloses(hidden, observation["settled"]["rect"])
        outputs = {}
        for name in physical:
            rows = [row for row in pixel_rows if row.get("output") == name]
            require(all(a["present_qpc"] < b["present_qpc"] for a, b in pairwise(rows)),
                    f"out-of-order desktop image updates on {name}")
            before = observation["before"]["qpc"]
            final_control = after_controls[name]["before"]
            limit = (observations[ROLES[index + 1]]["before"]["qpc"]
                     if index + 1 < len(ROLES) else min(entry["before"] for entry in after_controls.values()))
            require(before_controls[name]["clear"]["present_qpc"] < before < limit <= final_control,
                    f"pixel controls did not bracket {role} on {name}")
            require(all(valid_frame(control[key]) for control in
                        (before_controls[name], after_controls[name]) for key in ("marked", "clear")),
                    f"pixel control had accumulated or masked frames on {name}")
            outputs[name] = output_measurement(rows, before, limit, frequency)
        durations = [entry["exposureMs"] for entry in outputs.values()]
        if hooked or role == "splash":
            exceeded = any(entry["positiveFrames"] for entry in outputs.values())
        else:
            exceeded = any(entry["longestObservedSpanMs"] >= 50 or
                           (entry["exposureMs"] is not None and entry["exposureMs"] >= 50)
                           for entry in outputs.values())
        if exceeded or not placed:
            outcome = "failed"
        elif not valid_events or any(duration is None for duration in durations):
            outcome = "inconclusive"
        else:
            outcome = "passed"
        summaries[role] = {"outcome": outcome, "movedToHiddenOutput": placed,
                           "lifecycleVerified": valid_events, "windowEvents": lifecycle,
                           "outputs": outputs}

    outcomes = {summary["outcome"] for summary in summaries.values()}
    status = "failed" if "failed" in outcomes else "inconclusive" if "inconclusive" in outcomes else "passed"
    return {
        "status": status, "qpcFrequency": frequency, "markerPixelThreshold": MARKER_PIXELS,
        "physicalOutputs": physical, "hiddenOutput": hidden, "launch": root,
        "raceOutput": race_output, "beforeControls": before_controls, "afterControls": after_controls,
        "stages": summaries, "firstWindows": {
            "parent": observations["splash"]["before"],
            "child": observations["child"]["before"],
        },
    }
