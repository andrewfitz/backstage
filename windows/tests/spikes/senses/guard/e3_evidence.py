"""Verify paired E3 qualification traces from the private guest controller."""

import re

from check import boolean, number, object_log, require
from prevention import Process, bound_log, covers, matching_fixture, tick32, window_handle

TRIALS = 10_000
RESTORE_LIMIT_MS = 500
# GetTickCount's resolution and sampling around QueryPerformanceCounter allow
# modest disagreement. The QPC deadline itself does not use this tolerance.
TICK_TOLERANCE_MS = 32
TICK_MODULUS = 2**32


def verify_clock(slot, sample, frequency):
    command = tick32(slot, "command_tick32_ms")
    elapsed = (tick32(sample, "sample_tick32_ms") - command) % TICK_MODULUS
    qpc_interval = (sample["qpc"] - slot["qpc"]) * 1_000
    require(abs(qpc_interval - elapsed * frequency) <= TICK_TOLERANCE_MS * frequency,
            "focus sample and native command ticks disagree")
    return command, elapsed, qpc_interval


def verify_focus(slot, sample, attempt, recovery, observations, fixture, sink, frequency):
    trial = slot["trial"]
    end = number(attempt, "qpc_end", attempt["qpc"] + 1)
    require(number(attempt, "attempt_id", 1) == trial
            and slot["qpc"] <= attempt["qpc"] < end < sample["qpc"],
            "native fixture acknowledgement is missing from its focus trial")
    require(attempt["action"] == "activate" and boolean(attempt, "native_dispatch")
            and boolean(attempt, "native_result") and attempt["status"] == "accepted",
            "the owned fixture did not acknowledge an accepted native activation")
    require(len(observations) == 2,
            "each focus trial needs independent challenger acquisition and sink restoration")
    taken, restored = observations
    require(attempt["qpc"] <= taken["qpc"] < restored["qpc"] <= sample["qpc"]
            and boolean(taken, "fixture") and not boolean(taken, "sink")
            and window_handle(taken, "fixture_window", 1) == fixture.window
            and not boolean(restored, "fixture") and boolean(restored, "sink"),
            "unexpected independent foreground sequence during focus trial")
    require(not boolean(sample, "challenger_foreground") and boolean(sample, "front_restored")
            and window_handle(sample, "foreground_window", 1) == sink.window,
            "focus was not independently sampled at the original sink")
    command, elapsed, qpc_interval = verify_clock(slot, sample, frequency)
    native_taken = (tick32(taken, "tick32_ms") - command) % TICK_MODULUS
    native_restored = (tick32(restored, "tick32_ms") - command) % TICK_MODULUS
    require(native_taken <= native_restored <= elapsed,
            "independent native foreground events are outside their focus trial")
    if recovery is not None:
        require(qpc_interval <= RESTORE_LIMIT_MS * frequency,
                "settled sink measurement exceeded the restoration deadline")
        dispatch = number(slot, "recovery_command_qpc", end)
        require(taken["qpc"] <= dispatch,
                "cooperative recovery was dispatched before independent acquisition was observed")
        dispatch_tick = (tick32(slot, "recovery_command_tick32_ms") - command) % TICK_MODULUS
        require(native_taken <= dispatch_tick <= native_restored
                and abs((dispatch - slot["qpc"]) * 1_000 - dispatch_tick * frequency)
                    <= TICK_TOLERANCE_MS * frequency
                and dispatch <= recovery["qpc"] <= sample["qpc"] and dispatch <= restored["qpc"]
                and number(recovery, "attempt_id", 1) == trial
                and boolean(recovery, "recovery_accepted"),
                "missing authenticated cooperative recovery within the focus trial")


def phase(args, guarded, expected_integrity):
    name = "guarded" if guarded else "baseline"
    observer_path = getattr(args, name)
    first = object_log(observer_path)[0]
    nonce = first["run_nonce"]
    require(isinstance(nonce, str) and re.fullmatch("[0-9a-f]{32}", nonce),
            f"{name}: invalid run nonce")
    observer = bound_log(observer_path, nonce)
    stimulus = bound_log(getattr(args, f"stimulus_{name}"), nonce)
    events = bound_log(getattr(args, f"events_{name}"), nonce, foreground_only=True)
    fixture_trace = bound_log(getattr(args, f"fixture_{name}"), nonce)
    timing = bound_log(args.hook, nonce) if guarded else None
    sink = Process.from_row(first, "sink")
    fixture = Process.from_row(first, "fixture")
    frequency = number(first, "qpc_frequency", 1)
    require(sink.pid != fixture.pid and sink.window != fixture.window,
            f"{name}: expected two distinct owned windows")
    require(all(Process.from_row(row, "sink") == sink
                and Process.from_row(row, "fixture") == fixture
                and number(row, "qpc_frequency", 1) == frequency
                for row in observer + stimulus + (timing or [])),
            f"{name}: observer, controller or callback identity changed")
    require(all(number(row, "front_integrity") == expected_integrity
                and number(row, "probe_integrity") == 0x2000
                for row in (observer[0], observer[-1])),
            f"{name}: foreground or observer integrity was not verified")
    require(all(Process.from_row(row, "fixture") == fixture
                and number(row, "qpc_frequency", 1) == frequency and row["role"] == "fixture"
                for row in fixture_trace),
            f"{name}: native acknowledgement belongs to another fixture")
    require(all(matching_fixture(row, fixture) and Process.from_row(row, "sink") == sink
                and not boolean(row, "fixture_foreground") and boolean(row, "sink_foreground")
                for row in (events[0], events[-1])),
            f"{name}: event recorder did not bracket the two owned processes")
    require(all(covers(rows, stimulus[0]["qpc"], stimulus[-1]["qpc"])
                for rows in [observer, fixture_trace, events] + ([timing] if guarded else [])),
            f"{name}: capture boundaries do not cover the stimulus run")

    slots = stimulus[1:-1]
    samples = observer[1:-1]
    attempts = [row for row in fixture_trace[1:-1] if row["event"] == "activation_attempt"]
    recoveries = [row for row in fixture_trace[1:-1] if row["event"] == "recovery_ack"]
    callbacks = timing[1:-1] if guarded else []
    require(len(slots) == len(samples), f"{name}: missing stimulus or observer sample")
    require(len(attempts) + len(recoveries) == len(fixture_trace) - 2
            and number(fixture_trace[-1], "attempt_count") == len(attempts),
            f"{name}: incomplete fixture dispatch stream")
    require(len(recoveries) == (len(attempts) if guarded else 0),
            f"{name}: missing or unexpected authenticated recovery acknowledgements")
    require(all(row["event"] == "mouse_hook" for row in callbacks),
            f"{name}: unexpected callback record")
    focus_count = crossing_count = event_index = 0
    foreground = events[1:-1]
    durations = []
    previous = stimulus[0]["qpc"]
    for slot, sample in zip(slots, samples, strict=True):
        require(previous < slot["qpc"] < sample["qpc"] < stimulus[-1]["qpc"],
                f"{name}: overlapping stimulus intervals or a sample outside the run")
        start = event_index
        while event_index < len(foreground) and foreground[event_index]["qpc"] <= sample["qpc"]:
            require(foreground[event_index]["qpc"] >= slot["qpc"],
                    f"{name}: untraced foreground transition")
            event_index += 1
        observations = foreground[start:event_index]
        trial = number(slot, "trial", 1)
        require(number(sample, "trial", 1) == trial,
                f"{name}: sample trial differs from its stimulus")
        if sample["event"] == "focus":
            focus_count += 1
            require(slot["event"] == "focus_attempt" and trial == focus_count
                    and focus_count <= len(attempts),
                    f"{name}: unbound or unordered focus trial")
            recovery = recoveries[focus_count - 1] if guarded else None
            verify_focus(slot, sample, attempts[focus_count - 1], recovery, observations,
                         fixture, sink, frequency)
        else:
            crossing_count += 1
            require(sample["event"] == "crossing" and slot["event"] == "hardware_crossing"
                    and trial == crossing_count and not observations,
                    f"{name}: unbound cursor sample or foreground changed during crossing")
            physical_end = number(slot, "qpc_end", slot["qpc"] + 1)
            require(physical_end < sample["qpc"], f"{name}: cursor sampled before stimulus ended")
            require(boolean(sample, "inside_hidden") != guarded,
                    f"{name}: cursor did not demonstrate the expected crossing outcome")
            if guarded:
                require(crossing_count <= len(callbacks), "missing cursor guard callback")
                callback = callbacks[crossing_count - 1]
                require(number(callback, "trial", 1) == trial
                        and slot["qpc"] <= callback["qpc"] <= physical_end
                        and boolean(callback, "suppressed"),
                        "cursor callback did not suppress its traced hardware attempt")
                durations.append(number(callback, "duration_ns"))
        previous = sample["qpc"]

    require(event_index == len(foreground) and focus_count == len(attempts)
            and len(callbacks) == (crossing_count if guarded else 0),
            f"{name}: extra independent foreground, dispatch or callback evidence")
    require((focus_count == crossing_count == TRIALS if guarded
             else 1 <= focus_count <= TRIALS and 1 <= crossing_count <= TRIALS),
            f"{name}: missing focus or cursor trials")
    return nonce, focus_count, crossing_count, durations


def verify(args):
    expected_integrity = {"ordinary": 0x2000, "elevated": 0x3000}[args.case]
    baseline, *_ = phase(args, False, expected_integrity)
    guarded, focus, crossings, durations = phase(args, True, expected_integrity)
    require(baseline != guarded, "baseline and guarded phases must use distinct run nonces")
    p99 = sorted(durations)[(len(durations) * 99 + 99) // 100 - 1]
    require(p99 < 1_000_000, f"hook callback p99 {p99} ns exceeds the limit")
    return {"experiment": "E3", "case": args.case, "cursor_crossings": crossings,
            "focus_attempts": focus, "recorded_foreground_transitions": focus * 2,
            "focus_deadline_ms": RESTORE_LIMIT_MS, "hook_p99_ns": p99}
