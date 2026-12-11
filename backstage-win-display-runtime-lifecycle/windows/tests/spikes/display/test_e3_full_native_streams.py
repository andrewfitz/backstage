"""Native stream profile and interval regressions for the cursor-only checker."""

import hashlib
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import e3_full_evidence as evidence


PRIMARY = {"x": 0, "y": 0, "width": 1024, "height": 768}
LEASE = {"x": -1920, "y": -1016, "width": 1920, "height": 1080}
IDENTITY = {
    "runNonce": "a" * 32, "bounds": LEASE,
    "sink": {"pid": 100, "birth": 101, "hwnd": 102, "thread": 103},
    "fixture": {"pid": 200, "birth": 201, "hwnd": 202, "thread": 203},
    "trials": 1,
}
# The baseline pilot's role/record ordering and clock deltas, normalized to a
# new clock origin and stripped of private identity. The callback in this
# guarded-shaped test is illustrative, not a native timing result.
ORIGIN_QPC = 10_000_000
FREQUENCY = 24_000_000
ARM = 90_611_412
ORIGIN_SAMPLE = 90_627_760
PROBE_CROSS = 112_786_550
INDEPENDENT_CROSS = 113_597_776
OBSERVER_DONE = 121_956_861
EVENTS_DONE = 123_949_375
SUMMARY = 124_907_600
CONTROL_DONE = 127_421_795
SINK_DONE = 140_264_278
HOOK_START = ORIGIN_SAMPLE + 1_000
HOOK_END = HOOK_START + 317
DURATION = (HOOK_END - HOOK_START) * 1_000_000_000 // FREQUENCY


def native(event, offset, **extra):
    row = {"event": event, "qpc": ORIGIN_QPC + offset, "qpc_frequency": FREQUENCY,
           "run_nonce": IDENTITY["runNonce"], "cursor_mode": "guarded", "trial_count": 1,
           "front_integrity": 8192, "probe_integrity": 8192}
    for role in ("sink", "fixture"):
        for label, field in (("pid", "pid"), ("birth_100ns", "birth"), ("window", "hwnd"), ("thread", "thread")):
            row[f"{role}_{label}"] = IDENTITY[role][field]
    return dict(row, **extra)


def point(event, offset, observed=False, **extra):
    row = native(event, offset, x=0, y=32, **extra)
    if observed:
        row.update(foreground_is_sink=True, inside_hidden=False)
    return row


def recorder(role, event, offset):
    sink, fixture = IDENTITY["sink"], IDENTITY["fixture"]
    row = {"event": event, "qpc": ORIGIN_QPC + offset, "run_nonce": IDENTITY["runNonce"],
           "sink_pid": sink["pid"], "sink_birth_100ns": sink["birth"]}
    if role == "events":
        row.update(sink_window=f'{sink["hwnd"]:016X}', sink_foreground=True, fixture_foreground=False,
                   fixture_pid=fixture["pid"], fixture_birth_100ns=fixture["birth"])
    else:
        row["window"] = f'{sink["hwnd"]:016X}'
    return row


def fixture_rows():
    before = {"paths": [{"bounds": PRIMARY}, {"bounds": dict(LEASE, x=1024, y=0)}]}
    after = {"paths": [{"bounds": PRIMARY}, {"bounds": LEASE}]}
    placement = {"event": "diagnostic-edge-placement", "ms": 1,
                 "data": {"sharedEdgePixels": 64, "persisted": False, "primaryBounds": PRIMARY,
                          "slotBounds": LEASE, "activeBefore": before, "activeAfter": after,
                          "savedBefore": before, "savedAfter": before}}
    slot = {"event": "slot-ready", "run_nonce": IDENTITY["runNonce"], "bounds": LEASE,
            "fixture_pid": IDENTITY["fixture"]["pid"], "fixture_birth_100ns": IDENTITY["fixture"]["birth"]}
    return {
        "control.jsonl": [
            placement, slot, native("ready", 0), point("cursor-armed", ARM, trial=1),
            native("mouse_hook", HOOK_START, trial=1, qpc_end=ORIGIN_QPC + HOOK_END,
                   duration_ns=DURATION, suppressed=True, target_x=-8, target_y=32),
            point("cursor-crossing", PROBE_CROSS, trial=1, inside_hidden=False),
            native("cursor-repeat-summary", SUMMARY, cursor_only=True, count=1, hook_p99_ns=DURATION),
            native("done", CONTROL_DONE), {"event": "production-cleanup", "data": evidence.RESTORED},
        ],
        "observer.jsonl": [
            point("ready", 5_997_329, observed=True),
            point("cursor-origin", ORIGIN_SAMPLE, observed=True, trial=1),
            point("crossing", INDEPENDENT_CROSS, observed=True, trial=1),
            point("done", OBSERVER_DONE, observed=True),
        ],
        "events.jsonl": [recorder("events", "ready", 6_714_373), recorder("events", "done", EVENTS_DONE)],
        "sink.jsonl": [recorder("sink", "ready", -3_851_843), recorder("sink", "done", SINK_DONE)],
    }


class DoNotGradeWire:
    """Wire authentication is tested separately with production signing."""

    previous = "private host chain test pin"

    def __init__(self, *_):
        pass

    def trial(self, trial):
        if trial != 1:
            raise AssertionError("unexpected trial")
        return DURATION

    def close(self, count):
        if count != 1:
            raise AssertionError("unexpected trial count")


class NativeRecordRegression(unittest.TestCase):
    def verify(self, rows):
        inputs = {**rows, **{name: None for name in evidence.STDERR}, "loopback-wire.jsonl": []}
        with tempfile.TemporaryDirectory() as directory, patch.object(evidence, "WireAudit", DoNotGradeWire):
            root = Path(directory).resolve()
            meta = {}
            for name, items in inputs.items():
                path = root / name
                data = b"" if items is None else b"".join(
                    json.dumps(row, separators=(",", ":")).encode() + b"\n" for row in items
                )
                path.write_bytes(data)
                path.chmod(0o600)
                meta[name] = {"bytes": len(data), "records": None if items is None else len(items),
                              "sha256": hashlib.sha256(data).hexdigest()}
            # The stub represents the separately tested authentication and drain
            # of the eight wire records for a one-trial phase.
            meta["loopback-wire.jsonl"]["records"] = 8
            journal = root / "host-journal.jsonl"
            journal.touch(mode=0o600)
            host = {"callbackP99Ns": DURATION, "journalSignature": DoNotGradeWire.previous}
            return evidence.verify(root, journal, SimpleNamespace(), IDENTITY, meta, host, count=1)

    def test_actual_native_phase_label_and_clock_order(self):
        self.assertEqual(self.verify(fixture_rows()), DURATION)

    def test_cli_mode_name_is_not_the_native_record_label(self):
        rows = fixture_rows()
        rows["control.jsonl"][2]["cursor_mode"] = "cursor-repeat-guarded"
        with self.assertRaises(ValueError):
            self.verify(rows)

    def test_recorder_must_bracket_trials_even_if_its_own_clock_increases(self):
        for role, index, expires in (("events", 0, ARM + 1), ("events", 1, INDEPENDENT_CROSS - 1),
                                     ("events", 1, SUMMARY + 1), ("sink", 1, CONTROL_DONE - 1)):
            with self.subTest(role=role, index=index, expires=expires):
                rows = fixture_rows()
                rows[f"{role}.jsonl"][index]["qpc"] = ORIGIN_QPC + expires
                with self.assertRaises(ValueError):
                    self.verify(rows)

    def test_placement_must_show_exact_temporary_lease_and_unchanged_saved_readback(self):
        rows = fixture_rows()
        rows["control.jsonl"][0]["data"]["persisted"] = True
        with self.assertRaises(ValueError):
            self.verify(rows)

    def test_transient_foreground_change_invalidates_otherwise_covered_trials(self):
        rows = fixture_rows()
        rows["events.jsonl"].insert(1, {"event": "foreground", "sink": True})
        with self.assertRaises(ValueError):
            self.verify(rows)


if __name__ == "__main__":
    unittest.main()
