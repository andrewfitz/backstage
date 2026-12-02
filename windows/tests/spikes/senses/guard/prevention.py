"""Check E8 cooperative activation prevention evidence from an isolated test desktop."""

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import re
import sys
from typing import Any

from check import Key, TEST_KEYS, boolean, number, object_log, require


@dataclass(frozen=True)
class Process:
    pid: int
    birth: int
    window: int

    @classmethod
    def from_row(cls, row: dict[str, Any], role: str) -> "Process":
        pid = number(row, f"{role}_pid", 1)
        birth = number(row, f"{role}_birth_100ns", 1)
        field = "window" if role == "sink" and "window" in row else f"{role}_window"
        return cls(pid, birth, window_handle(row, field, 1))


def window_handle(row: dict[str, Any], field: str, minimum: int) -> int:
    value = row[field]
    require(isinstance(value, str) and re.fullmatch(r"(?:0[xX])?[0-9a-fA-F]+", value),
            f"{field}: expected a hexadecimal window handle")
    handle = int(value, 16)
    require(handle >= minimum, f"{field}: invalid window handle")
    return handle


def bound_log(path: Path, nonce: str, *, foreground_only: bool = False) -> list[dict[str, Any]]:
    rows = object_log(path)
    if foreground_only:
        require(all(row.get("event") in {
            "ready", "done", "foreground", "cursor", "window_create",
            "window_destroy", "window_show", "window_hide", "window_move",
        } for row in rows), f"{path}: unknown event")
        rows = [rows[0], *(row for row in rows[1:-1] if row["event"] == "foreground"), rows[-1]]
        identity_rows = rows
    else:
        # Key messages carry only a QPC timestamp and local key metadata.
        identity_rows = [row for row in rows if row.get("event") != "key" or "run_nonce" in row]
    require(all(row["run_nonce"] == nonce for row in identity_rows),
            f"{path}: run nonce mismatch")
    timestamps = [number(row, "qpc", 1) for row in rows]
    require(timestamps == sorted(timestamps) and timestamps[0] < timestamps[-1],
            f"{path}: invalid QPC order")
    return rows


def covers(rows: list[dict[str, Any]], first: int, last: int) -> bool:
    return rows[0]["qpc"] < first <= last < rows[-1]["qpc"]


def matching_fixture(row: dict[str, Any], fixture: Process) -> bool:
    return (number(row, "fixture_pid", 1), number(row, "fixture_birth_100ns", 1)) == (
        fixture.pid, fixture.birth)


def tick32(row: dict[str, Any], field: str) -> int:
    value = number(row, field)
    require(value < 2**32, f"{field}: expected an unsigned 32-bit tick")
    return value


def verify_phase(directory: Path, mode: str, expected: list[Key]) -> tuple[str, int]:
    fixture_path = directory / "fixture.jsonl"
    nonce = object_log(fixture_path)[0]["run_nonce"]
    require(isinstance(nonce, str) and re.fullmatch("[0-9a-f]{32}", nonce),
            f"{mode}: invalid run nonce")
    fixture_rows = bound_log(fixture_path, nonce)
    key_rows = bound_log(directory / "keys.jsonl", nonce)
    event_rows = bound_log(directory / "events.jsonl", nonce, foreground_only=True)
    stimulus = bound_log(directory / "stimulus.jsonl", nonce)

    fixture = Process.from_row(fixture_rows[0], "fixture")
    sink = Process.from_row(key_rows[0], "sink")
    require(fixture.pid != sink.pid and fixture.window != sink.window,
            f"{mode}: fixture and sink must be distinct owned windows")
    require(all(Process.from_row(row, "fixture") == fixture for row in fixture_rows),
            f"{mode}: fixture identity changed")
    require(Process.from_row(key_rows[-1], "sink") == sink,
            f"{mode}: sink identity changed")
    for row in (event_rows[0], event_rows[-1]):
        require(matching_fixture(row, fixture) and Process.from_row(row, "sink") == sink,
                f"{mode}: event recorder observed a different process")
        require(boolean(row, "sink_foreground") and not boolean(row, "fixture_foreground"),
                f"{mode}: the sink must be foreground at event recorder boundaries")
    frequency = number(stimulus[0], "qpc_frequency", 1)
    require(all(number(row, "qpc_frequency", 1) == frequency
                for row in fixture_rows + stimulus), f"{mode}: inconsistent QPC frequency")
    require(all(boolean(row, "cooperative_placement") == (mode == "guarded")
                for row in (fixture_rows[0], fixture_rows[-1])),
            f"{mode}: fixture did not report the required hook state")
    require(not boolean(fixture_rows[0], "fixture_foreground"),
            f"{mode}: challenger started in the foreground")
    require(all(row["role"] == "fixture" for row in fixture_rows),
            f"{mode}: expected fixture role")
    require(all(row["mode"] == mode for row in fixture_rows + stimulus),
            f"{mode}: evidence reported another phase")

    keys = key_rows[1:-1]
    require(all(row["event"] == "key" for row in keys), f"{mode}: unexpected key event")
    actual = [Key.from_row(row) for row in keys]
    if mode == "unguarded":
        require(actual != expected, "unguarded contention did not disrupt the sink stream")
    else:
        require(actual == expected, f"{mode}: sink stream differs from the expected stream")

    attempts = [row for row in fixture_rows[1:-1] if row["event"] == "activation_attempt"]
    fixture_keys = [row for row in fixture_rows[1:-1] if row["event"] == "key_edge"]
    require(len(attempts) + len(fixture_keys) == len(fixture_rows) - 2,
            f"{mode}: unexpected fixture event")
    slots = stimulus[1:-1]
    require(len(slots) * 2 == len(expected), f"{mode}: missing physical stimuli")
    require(len(attempts) == (0 if mode == "baseline" else len(slots)),
            f"{mode}: missing or unexpected activation requests")

    require(number(fixture_rows[-1], "attempt_count") == len(attempts)
            and number(fixture_rows[-1], "key_downs") ==
            sum(boolean(row, "down") for row in fixture_keys)
            and number(fixture_rows[-1], "key_ups") ==
            sum(not boolean(row, "down") for row in fixture_keys),
            f"{mode}: fixture totals disagree with logged observations")

    captures = (fixture_rows, key_rows, event_rows)
    require(all(covers(rows, stimulus[0]["qpc"], stimulus[-1]["qpc"]) for rows in captures),
            f"{mode}: capture did not cover the complete stimulus interval")

    foreground = event_rows[1:-1]
    for row in foreground:
        fixture_foreground = boolean(row, "fixture")
        sink_foreground = boolean(row, "sink")
        require(not (fixture_foreground and sink_foreground),
                f"{mode}: ambiguous foreground observation")
        tick32(row, "tick32_ms")
        if fixture_foreground:
            require(window_handle(row, "fixture_window", 1) == fixture.window,
                    f"{mode}: foreground observer reported a different challenger window")
        if mode != "unguarded":
            require(sink_foreground, f"{mode}: focus left the test sink")

    expected_fixture_text = []
    confirmed_disruptions = 0
    seen_sink_keys = seen_fixture_keys = 0
    previous_end = stimulus[0]["qpc"]
    for trial, slot in enumerate(slots, start=1):
        require(slot["event"] == "physical_key" and number(slot, "trial", 1) == trial,
                f"{mode}: unexpected stimulus record")
        physical_start = slot["qpc"]
        physical_end = number(slot, "qpc_end", physical_start + 1)
        physical_tick = tick32(slot, "physical_start_tick32")
        require(previous_end < physical_start < physical_end < stimulus[-1]["qpc"],
                f"{mode}: overlapping or unbounded physical key stimuli")
        letter = slot["letter"]
        pair = expected[2 * trial - 2: 2 * trial]
        require(isinstance(letter, str) and TEST_KEYS.get(letter) == (pair[0].vk, pair[0].scan),
                f"{mode}: traced letter differs from expected stream")

        sink_pair = [row for row in keys if physical_start < row["qpc"] < physical_end]
        challenger_pair = [row for row in fixture_keys
                           if physical_start < row["qpc"] < physical_end]
        seen_sink_keys += len(sink_pair)
        seen_fixture_keys += len(challenger_pair)

        if mode != "baseline":
            attempt = attempts[trial - 1]
            verify_attempt(mode, trial, slot, attempt, previous_end)
            earlier = [row for row in foreground if row["qpc"] < attempt["qpc"]]
            require(not earlier or earlier[-1]["sink"],
                    f"{mode}: attempt did not start from the focused sink")
        if challenger_pair:
            require(mode == "unguarded" and not sink_pair,
                    f"{mode}: delivered test keys to the challenger unexpectedly")
            require([boolean(row, "down") for row in challenger_pair] == [True, False],
                    "unguarded: challenger did not receive one complete key pair")
            require(attempt["status"] == "accepted" and boolean(attempt, "fixture_foreground"),
                    "unguarded: attempted activation did not report success")
            changes = [row for row in foreground if row["qpc"] <= physical_end]
            require(changes and changes[-1]["fixture"]
                    and attempt["qpc"] <= changes[-1]["qpc"] < physical_start
                    and all(row["fixture"] for row in changes if physical_start <= row["qpc"]),
                    "unguarded: no independent challenger acquisition for the lost key")
            # WinEvent callbacks can queue. Check the native transition tick
            # as well as callback QPC, accounting for a 32-bit tick wrap.
            command_tick = tick32(slot, "attempt_command_tick32")
            transition_tick = tick32(changes[-1], "tick32_ms")
            require((transition_tick - command_tick) % 2**32
                    <= (physical_tick - command_tick) % 2**32,
                    "unguarded: native foreground transition preceded the traced activation")
            confirmed_disruptions += 1
            expected_fixture_text.append(letter)
        else:
            require([Key.from_row(row) for row in sink_pair] == pair,
                    f"{mode}: physical stimulus has an inexact or unobserved key pair")
        previous_end = physical_end

    require(seen_sink_keys == len(keys) and seen_fixture_keys == len(fixture_keys),
            f"{mode}: untraced keyboard observations")
    require(fixture_rows[-1]["text"] == "".join(expected_fixture_text),
            f"{mode}: challenger text differs from observed delivery")
    if mode == "unguarded":
        require(confirmed_disruptions >= 2,
                "unguarded: require two distinct observed challenger acquisitions and lost keys")

    return nonce, len(keys)


def verify_attempt(mode: str, trial: int, slot: dict[str, Any],
                   attempt: dict[str, Any], previous_end: int) -> None:
    dispatched = number(slot, "attempt_command_qpc", previous_end + 1)
    command_tick = tick32(slot, "attempt_command_tick32")
    physical_tick = tick32(slot, "physical_start_tick32")
    tick_duration = (physical_tick - command_tick) % 2**32
    qpc_duration = (slot["qpc"] - dispatched) * 1_000 / slot["qpc_frequency"]
    require(abs(tick_duration - qpc_duration) <= 32,
            f"{mode}: invalid native tick interval for activation request")
    attempt_end = number(attempt, "qpc_end", attempt["qpc"] + 1)
    require(dispatched <= attempt["qpc"] < attempt_end < slot["qpc"]
            and number(attempt, "attempt_id", 1) == trial,
            f"{mode}: activation request missing from its traced interval")
    accepted = boolean(attempt, "native_result")
    require(attempt["action"] == "activate" and boolean(attempt, "native_dispatch")
            and attempt["status"] == ("accepted" if accepted else "denied"),
            f"{mode}: activation request failed to reach Windows")
    if mode == "guarded":
        require(not boolean(attempt, "fixture_foreground"),
                "guarded: the challenger reported acquiring foreground")


def verify(root: Path, sequence: str) -> dict[str, Any]:
    require(2 <= len(sequence) <= 200 and all(char in TEST_KEYS for char in sequence),
            "use 2 to 200 US-layout letters drawn from asdfjkl")
    expected = [Key(*TEST_KEYS[char], down, False)
                for char in sequence for down in (True, False)]
    phases = ("baseline", "unguarded", "guarded")
    results = [verify_phase(root / mode, mode, expected) for mode in phases]
    require(len({nonce for nonce, _ in results}) == len(phases),
            "each phase must carry a distinct run nonce")
    return {"experiment": "E8", "proof": "cooperative_activation_prevention",
            "verified_key_messages": results[-1][1]}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sequence", required=True)
    parser.add_argument("--evidence", type=Path, required=True,
                        help="directory containing baseline, unguarded, and guarded logs")
    args = parser.parse_args()
    try:
        print(json.dumps(verify(args.evidence, args.sequence), sort_keys=True))
    except (OSError, KeyError, TypeError, ValueError) as error:
        print(f"E8 prevention evidence rejected: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
