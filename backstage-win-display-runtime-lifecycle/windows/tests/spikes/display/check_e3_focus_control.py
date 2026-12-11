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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("controller")
    parser.add_argument("observer")
    args = parser.parse_args()
    try:
        print(json.dumps(verify(read(args.controller), read(args.observer))))
    except (ValueError, TypeError, KeyError, OSError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
