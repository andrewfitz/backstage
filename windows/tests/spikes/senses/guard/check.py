"""Check E3/E8 evidence from the dedicated Windows guest."""

import argparse
from dataclasses import dataclass
import json
import math
from pathlib import Path
import sys
from typing import Any


def require(condition: bool, reason: str) -> None:
    if not condition:
        raise ValueError(reason)


def object_log(path: Path) -> list[dict[str, Any]]:
    rows = [json.loads(line) for line in path.read_text(encoding="utf-8-sig").splitlines()]
    require(all(isinstance(row, dict) for row in rows), f"{path}: expected JSON objects")
    require(len(rows) >= 2, f"{path}: missing run boundaries")
    require(rows[0].get("event") == "ready", f"{path}: missing initial ready")
    require(rows[-1].get("event") == "done", f"{path}: missing final done")
    require(not any(row.get("event") in {"ready", "done"} for row in rows[1:-1]),
            f"{path}: multiple runs in one log")
    return rows


def number(row: dict[str, Any], field: str, minimum: int = 0) -> int:
    value = row[field]
    if type(value) is not int or value < minimum:
        raise ValueError(f"{field}: expected integer >= {minimum}")
    return value


def boolean(row: dict[str, Any], field: str) -> bool:
    value = row[field]
    if type(value) is not bool:
        raise ValueError(f"{field}: expected boolean")
    return value


def events_saw_challenger(rows: list[dict[str, Any]]) -> bool:
    require(not boolean(rows[0], "fixture_foreground"),
            "the independent event recorder started with the challenger foreground")
    return any(boolean(row, "fixture") for row in rows[1:-1] if row["event"] == "foreground")


@dataclass(frozen=True)
class Key:
    vk: int
    scan: int
    down: bool
    extended: bool

    @classmethod
    def from_row(cls, row: dict[str, Any]) -> "Key":
        require(number(row, "repeat", 1) == 1, "unexpected key autorepeat")
        return cls(number(row, "vk", 1), number(row, "scan", 1),
                   boolean(row, "down"), boolean(row, "extended"))


# The physical scan codes and virtual keys for US keyboard A, S, D, F, J, K, L.
TEST_KEYS = {"a": (0x41, 0x1E), "s": (0x53, 0x1F), "d": (0x44, 0x20),
             "f": (0x46, 0x21), "j": (0x4A, 0x24), "k": (0x4B, 0x25),
             "l": (0x4C, 0x26)}


def sink_stream(path: Path) -> list[Key]:
    rows = object_log(path)[1:-1]
    require(all(row.get("event") == "key" for row in rows),
            f"{path}: unknown key-recorder event")
    times = [number(row, "elapsed_ms") for row in rows]
    require(times == sorted(times), f"{path}: key timestamps out of order")
    return [Key.from_row(row) for row in rows]


def check_e8(args: argparse.Namespace) -> dict[str, Any]:
    require(1 <= len(args.sequence) <= 200 and all(char in TEST_KEYS for char in args.sequence),
            "use 1 to 200 US-layout letters drawn from asdfjkl")
    expected = [Key(*TEST_KEYS[char], down, False)
                for char in args.sequence for down in (True, False)]
    require(sink_stream(args.keys_baseline) == expected,
            "the hardware-only baseline did not deliver the exact key stream")
    require(events_saw_challenger(object_log(args.events_challenge)),
            "the unguarded control never gave focus to the challenger")
    require(sink_stream(args.keys_challenge) != expected,
            "the unguarded challenge did not disrupt hardware delivery")
    require(events_saw_challenger(object_log(args.events_guarded)),
            "the foreground recorder did not observe the contention needed to test replay")
    guarded = sink_stream(args.keys_guarded)
    require(guarded == expected,
            f"guarded key delivery differs from the expected sequence ({len(guarded)} of "
            f"{len(expected)} expected messages observed)")
    # The managed fixture's text readback is collected after recording. It must
    # remain blank even when the sink received all expected keys (duplicate delivery).
    require(args.challenger_text.read_text(encoding="utf-8-sig") == "",
            "the managed fixture's edit was not empty after the guarded challenge")
    return {"experiment": "E8", "verified_key_messages": len(guarded)}


def check_e3(args: argparse.Namespace) -> dict[str, Any]:
    expected_integrity = {"ordinary": 0x2000, "elevated": 0x3000}[args.case]
    baseline = object_log(args.baseline)
    guarded = object_log(args.guarded)
    for rows in (baseline, guarded):
        require(number(rows[0], "front_integrity") == expected_integrity,
                f"expected a verified {args.case} foreground window")
        require(number(rows[0], "probe_integrity") == 0x2000,
                "the observer must run at medium integrity")
    require(events_saw_challenger(object_log(args.events_baseline)),
            "the independent recorder did not observe an unguarded focus grab")
    observed = events_saw_challenger(object_log(args.events_guarded))
    require(any(boolean(row, "inside_hidden") for row in baseline[1:-1]
                if row["event"] == "crossing"), "the unguarded cursor never reached the hidden output")
    crossings = [row for row in guarded[1:-1] if row["event"] == "crossing"]
    focus = [row for row in guarded[1:-1] if row["event"] == "focus"]
    for trials in (crossings, focus):
        require([number(row, "trial", 1) for row in trials] == list(range(1, 10_001)),
                "expected 10,000 consecutively numbered observations per stimulus")
    require(not any(boolean(row, "inside_hidden") for row in crossings),
            "cursor entered the hidden output")
    require(not any(boolean(row, "challenger_foreground") for row in focus)
            and all(boolean(row, "front_restored") for row in focus),
            "focus was not restored to the foreground test window")
    timing = object_log(args.hook)
    require(all(row["event"] == "mouse_hook" for row in timing[1:-1]),
            "hook log includes unknown events")
    require([number(row, "trial", 1) for row in timing[1:-1]] == list(range(1, 10_001)),
            "expected one timed hook callback for each tagged cursor crossing")
    latency = sorted(number(row, "duration_ns") for row in timing[1:-1])
    p99 = latency[math.ceil(len(latency) * 0.99) - 1]
    require(p99 < 1_000_000, f"hook callback p99 {p99} ns exceeds the limit")
    return {"experiment": "E3", "case": args.case, "cursor_crossings": len(crossings),
            "focus_attempts": len(focus), "recorded_foreground_transitions": observed,
            "hook_p99_ns": p99}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    experiments = parser.add_subparsers(dest="experiment", required=True)
    e3 = experiments.add_parser("e3")
    e3.add_argument("--case", choices=("ordinary", "elevated"), required=True)
    for name in ("baseline", "guarded", "events-baseline", "events-guarded", "hook"):
        e3.add_argument(f"--{name}", type=Path, required=True)
    e3.set_defaults(check=check_e3)
    e8 = experiments.add_parser("e8")
    e8.add_argument("--sequence", required=True)
    for name in ("keys-baseline", "keys-challenge", "events-challenge", "keys-guarded",
                 "events-guarded", "challenger-text"):
        e8.add_argument(f"--{name}", type=Path, required=True)
    e8.set_defaults(check=check_e8)
    args = parser.parse_args()
    try:
        print(json.dumps(args.check(args), sort_keys=True))
    except (OSError, KeyError, ValueError) as error:
        print(f"guard evidence rejected: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
