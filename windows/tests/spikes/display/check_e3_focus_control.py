"""Check a single private E3 intrusion/self-yield diagnostic from separate logs."""

import argparse
import json


def require(condition, message):
    if not condition:
        raise ValueError(message)


def one(records, event):
    matches = [record for record in records if record["event"] == event]
    require(len(matches) == 1, f"Expected exactly one {event} record")
    return matches[0]


def identity(record, prefix):
    values = (
        record[f"{prefix}_pid"], record[f"{prefix}_birth_100ns"],
        int(record[f"{prefix}_window"], 16),
    )
    require(all(type(value) is int and value > 0 for value in values), "Invalid native identity")
    return values


def verify(controller, observer):
    names = (
        "fixture-yield-initial-sink", "activation_attempt", "guard-interruption-observed",
        "fixture-self-yield", "sink-after-fixture-yield", "fixture-yield-final-sink",
    )
    initial, attempt, interruption, release, settled, final = (
        one(controller, name) for name in names
    )
    one(controller, "done")
    ready, done = (one(observer, name) for name in ("ready", "done"))
    events = [row for row in observer if row["event"] == "foreground"]
    require(len(events) == 2, "Expected only the challenger and sink foreground transitions")
    taken, restored = events
    nonce = initial["run_nonce"]
    require(isinstance(nonce, str) and len(nonce) == 32 and all(c in "0123456789abcdef" for c in nonce),
            "Invalid E3 nonce")
    require(all(row["run_nonce"] == nonce for row in (
        attempt, interruption, release, settled, final, ready, done, taken, restored,
    )), "Mismatched run nonce")
    sink = identity(initial, "foreground")
    challenger = identity(attempt, "fixture")
    require(sink[0] != challenger[0], "Expected separate owned processes")
    require(identity(release, "fixture") == challenger
            and identity(interruption, "foreground") == challenger
            and identity(taken, "foreground") == challenger
            and taken["foreground_thread"] == interruption["foreground_thread"],
            "Independent challenger identity differs")
    require(all(identity(row, "foreground") == sink
                and row["foreground_thread"] == initial["foreground_thread"]
                for row in (settled, final, ready, restored, done)),
            "Independent original sink identity differs")
    require(attempt["mode"] == release["mode"] == "focus-control"
            and attempt["attempt_id"] == release["attempt_id"] == 1
            and attempt["native_dispatch"] is True and attempt["native_result"] is True
            and attempt["fixture_foreground"] is True,
            "Missing positive native activation or exact cooperative yield")
    require(all(row["foreground_integrity"] == 0x2000 for row in (initial, interruption, settled, final)),
            "Expected verified ordinary foreground throughout")
    frequency = initial["qpc_frequency"]
    require(type(frequency) is int and frequency > 0
            and all(row["qpc_frequency"] == frequency for row in (
                attempt, interruption, release, settled, final,
            )), "Invalid QPC frequency")
    require(0 < ready["qpc"] <= initial["qpc"] < attempt["qpc"] <= attempt["qpc_end"]
            <= interruption["qpc"] < release["qpc"] <= release["qpc_end"] <= settled["qpc"]
            <= done["qpc"] <= final["qpc"], "Invalid diagnostic sample ordering")
    require(attempt["qpc"] <= taken["qpc"] < release["qpc"]
            <= restored["qpc"] <= done["qpc"], "Independent callbacks do not bracket the yield")
    require((interruption["qpc"] - attempt["qpc"]) * 2 <= frequency,
            "Guard interruption was not observed within 500 ms of native activation")
    require((settled["qpc"] - release["qpc"]) * 2 <= frequency
            and (restored["qpc"] - release["qpc"]) * 2 <= frequency,
            "Exact sink was not observed within 500 ms of cooperative yield")
    return {"diagnostic": "guard interruption followed by fixture self-yield",
            "run_nonce": nonce, "settled_elapsed_qpc": settled["qpc"] - release["qpc"],
            "qpc_frequency": frequency}


def read(path):
    with open(path, encoding="utf-8") as stream:
        return [json.loads(line) for line in stream if line.strip()]


def verify_repeat(controller, observer, count):
    require(type(count) is int and count in (2, 10_000), "Unexpected repeated focus count")
    initial = one(controller, "fixture-yield-initial-sink")
    final = one(controller, "fixture-yield-final-sink")
    one(controller, "done")
    ready, done = (one(observer, event) for event in ("ready", "done"))
    nonce = initial["run_nonce"]
    require(isinstance(nonce, str) and len(nonce) == 32 and all(c in "0123456789abcdef" for c in nonce),
            "Invalid E3 nonce")
    sink = identity(initial, "foreground")
    start = ("focus-cycle-started", "activation_attempt", "guard-interruption-observed",
             "focus-cycle-recovery-dispatch", "fixture-self-yield", "sink-after-fixture-yield")
    rearm = ("fixture-rearmed", "focus-cycle-rearmed")
    rows = [row for row in controller if row["event"] in start + rearm]
    transitions = [row for row in observer if row["event"] == "foreground"]
    require(len(rows) == count * 8 - 2 and len(transitions) == count * 2,
            "Missing or extra focus-cycle records")
    require(all(row["run_nonce"] == nonce for row in rows + transitions + [ready, done, final]),
            "Mismatched focus-cycle nonce")
    frequency = initial["qpc_frequency"]
    require(type(frequency) is int and frequency > 0
            and all(row["qpc_frequency"] == frequency for row in rows + [final]),
            "Invalid focus-cycle QPC frequency")
    require(all(type(row["qpc"]) is int and row["qpc"] > 0
                for row in rows + transitions + [initial, final, ready, done]),
            "Invalid focus-cycle QPC value")
    challenger = identity(rows[1], "fixture")
    require(challenger[0] != sink[0] and challenger[2] != sink[2], "Owned focus identities overlap")
    challenge_thread = rows[2]["foreground_thread"]
    sink_thread = initial["foreground_thread"]

    def foreground(row, expected, thread):
        return identity(row, "foreground") == expected and row["foreground_thread"] == thread

    def ticks(row, origin):
        tick = row["tick32_ms"]
        require(type(tick) is int and 0 <= tick < 2**32, "Invalid native event tick")
        return (tick - origin) % 2**32

    require(all(foreground(row, sink, sink_thread) for row in (ready, done, final))
            and ready["qpc"] <= initial["qpc"] <= done["qpc"] <= final["qpc"],
            "Independent recorder did not bracket the original sink")
    prior = initial["qpc"]
    longest = 0
    for trial in range(1, count + 1):
        offset = (trial - 1) * 8
        cycle = rows[offset:offset + (8 if trial < count else 6)]
        require(tuple(row["event"] for row in cycle) == start + (rearm if trial < count else ())
                and all(row["attempt_id"] == trial for row in cycle),
                "Unordered focus cycle or rearm")
        begin, attempt, notice, dispatch, release, settled = cycle[:6]
        taken, restored = transitions[(trial - 1) * 2:trial * 2]
        require(all(identity(row, "fixture") == challenger and row["mode"] == "focus-repeat"
                    for row in (attempt, release)) and attempt["native_dispatch"] is True
                and attempt["native_result"] is True and attempt["fixture_foreground"] is True,
                "Missing exact native activation or cooperative yield")
        require(all(foreground(row, challenger, challenge_thread) for row in (notice, dispatch, taken))
                and all(foreground(row, sink, sink_thread) for row in (begin, settled, restored)),
                "Focus cycle changed an exact foreground identity")
        require(all(row["foreground_integrity"] == 0x2000 for row in (begin, notice, dispatch, settled)),
                "Focus cycle lost ordinary foreground scope")
        require(prior < begin["qpc"] <= attempt["qpc"] <= attempt["qpc_end"] <= notice["qpc"]
                <= dispatch["qpc"] <= release["qpc"] <= release["qpc_end"] <= settled["qpc"]
                and attempt["qpc"] <= taken["qpc"] <= dispatch["qpc"]
                and release["qpc"] <= restored["qpc"] <= done["qpc"],
                "Acquisition, independent observation, recovery or settlement was reordered")
        origin = begin["tick32_ms"]
        require(ticks(begin, origin) == 0, "Invalid native clock origin")
        sample = ticks(settled, origin)
        require(ticks(taken, origin) <= ticks(dispatch, origin) <= ticks(restored, origin) <= sample
                and abs((settled["qpc"] - begin["qpc"]) * 1000 - sample * frequency) <= 32 * frequency,
                "Native foreground event ticks do not match the observed focus cycle")
        duration = max(settled["qpc"], restored["qpc"]) - begin["qpc"]
        require(duration * 2 <= frequency, "The complete observed cycle exceeded 500 ms")
        longest = max(longest, duration)
        prior = max(settled["qpc"], restored["qpc"])
        if trial < count:
            shown, armed = cycle[6:]
            require(identity(shown, "fixture") == challenger and shown["mode"] == "focus-repeat"
                    and foreground(armed, sink, sink_thread) and armed["foreground_integrity"] == 0x2000
                    and prior <= shown["qpc"] <= armed["qpc"],
                    "Rearm preceded exact sink restoration or changed fixture identity")
            prior = armed["qpc"]
    require(prior <= done["qpc"], "Recorder completed before the last focus cycle")
    return {"diagnostic": "guard interruptions followed by cooperative fixture recovery",
            "focus_cycles": count, "run_nonce": nonce,
            "maximum_settled_elapsed_qpc": longest, "qpc_frequency": frequency}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("controller")
    parser.add_argument("observer")
    parser.add_argument("--trials", type=int, choices=(1, 2, 10_000), default=1)
    args = parser.parse_args()
    try:
        controller, observer = read(args.controller), read(args.observer)
        result = verify(controller, observer) if args.trials == 1 else verify_repeat(controller, observer, args.trials)
        print(json.dumps(result))
    except (ValueError, TypeError, KeyError, OSError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
