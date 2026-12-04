"""Offline regression tests for desktop observation evidence."""

import json
from pathlib import Path
import tempfile
import unittest

from desktop import _validate_observation


class DesktopObservationTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        nonce = "0123456789abcdef" * 2
        birth = 134136000000000000
        self.observation = {
            "pid": 152,
            "fixture_birth_100ns": birth,
            "run_nonce": nonce,
            "operation_qpc": [1300, 1800],
            "user_outputs": ["DISPLAY1"],
            "events": "events.jsonl",
            "pixels": "pixels.jsonl",
            "control": "control.jsonl",
            "events_exit": 0,
            "pixels_exit": 0,
            "control_exit": 0,
        }
        scope = {
            "fixture_pid": 152,
            "fixture_birth_100ns": birth,
            "run_nonce": nonce,
            "foreground_pid": 151,
        }
        self.events = [
            dict(scope, event="ready", qpc=1200, fixture_foreground=False),
            dict(scope, event="done", qpc=1900),
        ]
        ready = {"event": "ready", "outputs": 1}
        done = {"event": "done"}
        frame = {
            "event": "frame",
            "output": "DISPLAY1",
            "masked": False,
            "accumulated": 1,
            "pink": 0,
            "green": 0,
        }
        self.write("pixels", [ready] + [
            dict(frame, present_qpc=stamp) for stamp in (1200, 1500, 1900)
        ] + [done])
        self.write("control", [ready, dict(frame, pink=1000), done])

    def write(self, stream, records):
        path = self.root / self.observation[stream]
        path.write_text("".join(json.dumps(row) + "\n" for row in records), encoding="utf-8-sig")

    def check(self, events):
        self.write("events", events)
        _validate_observation(self.root, self.observation)

    def test_bound_stream_spans_operation_without_fixture_foreground(self):
        self.check(self.events)

    def test_unscoped_and_mismatched_streams(self):
        with self.assertRaisesRegex(AssertionError, "does not identify"):
            self.check([{"event": "ready", "fixture_foreground": False}, {"event": "done"}])
        for index in (0, 1):
            for field, foreign in (("fixture_pid", 151), ("fixture_birth_100ns", 1),
                                   ("run_nonce", "f" * 32)):
                with self.subTest(index=index, field=field):
                    events = self.events.copy()
                    events[index] = dict(events[index], **{field: foreign})
                    with self.assertRaisesRegex(AssertionError, "does not identify"):
                        self.check(events)

    def test_event_stream_must_cover_both_sides_of_operation(self):
        for start, end in ((900, 1200), (1301, 1900), (1200, 1799), (1300, 1800)):
            with self.subTest(start=start, end=end):
                with self.assertRaisesRegex(AssertionError, "cover the entire operation"):
                    self.check([dict(self.events[0], qpc=start), dict(self.events[1], qpc=end)])

    def test_truncated_and_concatenated_streams(self):
        with self.assertRaisesRegex(AssertionError, "incomplete recorder stream"):
            self.check(self.events[:1])
        with self.assertRaisesRegex(AssertionError, "unexpected recorder boundary"):
            self.check(self.events * 2)

    def test_foreground_pid_cannot_identify_fixture_at_stop(self):
        with self.assertRaisesRegex(AssertionError, "shows fixture foreground"):
            self.check([self.events[0], dict(self.events[1], foreground_pid=152)])

    def test_foreground_event_from_other_run(self):
        event = {"event": "foreground", "fixture": False, "foreground_pid": 151, "run_nonce": "f" * 32}
        with self.assertRaisesRegex(AssertionError, "foreground event belongs to another run"):
            self.check([self.events[0], event, self.events[1]])
