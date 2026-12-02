import json
import tempfile
import unittest
from pathlib import Path

from check import check_input


class InputEvidenceTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        self.probe = root / "probe.jsonl"
        self.events = root / "events.jsonl"
        nonce = "0123456789abcdef" * 2
        probe_scope = {
            "fixturePid": 152,
            "fixtureBirth100ns": 134136000000000000,
            "runNonce": nonce,
            "operation": "posted-click",
            "activation": "pretend",
        }
        recorder_scope = {
            "fixture_pid": probe_scope["fixturePid"],
            "fixture_birth_100ns": probe_scope["fixtureBirth100ns"],
            "run_nonce": nonce,
        }
        self.probe_rows = [
            dict(probe_scope, event="ready", readyQpc=1000),
            dict(
                probe_scope, event="input-result",
                actionStartQpc=1300, actionEndQpc=1800,
                outcome="observed", expected=True, observed=True,
                observation={
                    "foregroundEvents": 0,
                    "foregroundStillControl": True,
                    "cursorAtInitialPosition": True,
                },
            ),
        ]
        self.event_rows = [
            dict(recorder_scope, event="ready", qpc=1200, fixture_foreground=False),
            dict(recorder_scope, event="done", qpc=1900),
        ]

    def check(self, event_rows=None):
        for path, rows in (
            (self.probe, self.probe_rows),
            (self.events, self.event_rows if event_rows is None else event_rows),
        ):
            path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
        check_input(self.probe, self.events)

    def test_matching_trace_covers_action(self):
        self.check()

    def test_exact_foreground_control_at_both_boundaries(self):
        self.probe_rows[0]["foregroundControl"] = 0xC1234
        rows = [dict(row, foreground_window="00000000000C1234") for row in self.event_rows]
        self.check(rows)
        rows[1]["foreground_window"] = "00000000000C1235"
        with self.assertRaisesRegex(ValueError, "foreground control at both boundaries"):
            self.check(rows)

    def test_launch_foreground_failure_survives_missing_ready_and_result(self):
        self.probe_rows = [
            {"event": "input-phase", "phase": "fixture-launch-end", "tick64Ms": 30},
            {"event": "foreground-callback", "eventTick64Ms": 32, "windowPid": 152},
            {"event": "foreground-violation"},
            {"event": "input-phase", "phase": "fixture-window-discovery-end", "tick64Ms": 45},
        ]
        with self.assertRaisesRegex(ValueError, "between fixture-launch-end and fixture-window-discovery-end"):
            self.check([])

    def test_other_run_or_process_is_rejected(self):
        for field, value in (
            ("fixture_pid", 153),
            ("fixture_birth_100ns", 134136000000000001),
            ("run_nonce", "a" * 32),
        ):
            with self.subTest(field=field):
                with self.assertRaisesRegex(ValueError, "probe and recorder do not agree"):
                    self.check([dict(row, **{field: value}) for row in self.event_rows])

    def test_unsupported_untimed_trace_cannot_pass(self):
        with self.assertRaisesRegex(ValueError, "recorder trace lacks bound fixture identity or QPC timestamps"):
            self.check([{"event": "ready", "fixture_foreground": False}, {"event": "done"}])

    def test_done_record_must_match_ready(self):
        with self.assertRaisesRegex(ValueError, "do not agree on runNonce"):
            self.check([self.event_rows[0], dict(self.event_rows[1], run_nonce="a" * 32)])

    def test_probe_result_must_match_ready(self):
        self.probe_rows[1]["runNonce"] = "a" * 32
        with self.assertRaisesRegex(ValueError, "do not agree on runNonce"):
            self.check()

    def test_nonoverlapping_or_partial_coverage_is_rejected(self):
        for start, end in ((1110, 1200), (1350, 1900), (1810, 1900), (1200, 1700), (950, 1900)):
            with self.subTest(start=start, end=end):
                with self.assertRaisesRegex(ValueError, "did not observe the entire input action"):
                    self.check([
                        dict(self.event_rows[0], qpc=start),
                        dict(self.event_rows[1], qpc=end),
                    ])

    def test_independent_foreground_and_cursor_changes_are_rejected(self):
        for event in ("foreground", "cursor"):
            with self.subTest(event=event):
                with self.assertRaisesRegex(ValueError, "recorder saw a foreground or cursor change"):
                    self.check([self.event_rows[0], {"event": event}, self.event_rows[1]])

    def test_delayed_callback_is_attributed_by_event_epoch(self):
        self.probe_rows[1:1] = [
            {"event": "input-phase", "phase": phase, "tick64Ms": ticks}
            for phase, ticks in [
                ("fixture-window-ready", 10), ("uia-connect-start", 40),
                ("uia-connect-end", 60), ("submit-start", 70), ("submit-end", 80),
            ]
        ]
        foreground = {
            "event": "foreground", "event_tick64_ms": 55, "foreground_pid": 152,
            "callback_tick64_ms": 90, "qpc": 1790,
        }
        with self.assertRaisesRegex(ValueError, "between uia-connect-start and uia-connect-end"):
            self.check([self.event_rows[0], foreground, self.event_rows[1]])

    def test_timing_boundary_is_reported_without_claiming_causality(self):
        self.probe_rows[1:1] = [
            {"event": "input-phase", "phase": phase, "tick64Ms": 70}
            for phase in ("target-search-end", "submit-start")
        ]
        foreground = {
            "event": "foreground", "event_tick64_ms": 70, "foreground_pid": 152,
            "callback_tick64_ms": 90, "qpc": 1790,
        }
        with self.assertRaisesRegex(ValueError, "shares an uptime tick with target-search-end, submit-start"):
            self.check([self.event_rows[0], foreground, self.event_rows[1]])


if __name__ == "__main__":
    unittest.main()
