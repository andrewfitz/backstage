import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from check import check_e3


def capture(nonce, guarded, trials):
    identity = {
        "run_nonce": nonce, "qpc_frequency": 1000,
        "fixture_pid": 10, "fixture_birth_100ns": 4, "fixture_window": "0xA0",
        "sink_pid": 11, "sink_birth_100ns": 5, "sink_window": "0xB0",
    }

    def row(event, qpc, **fields):
        return dict(identity, event=event, qpc=qpc, **fields)

    integrity = {"front_integrity": 0x2000, "probe_integrity": 0x2000}
    sink_foreground = {"sink_foreground": True, "fixture_foreground": False}
    observer = [row("ready", 100, **integrity)]
    events = [row("ready", 100, **sink_foreground)]
    stimulus = [row("ready", 110)]
    fixture = [row("ready", 100, role="fixture")]
    hook = [row("ready", 100)]

    for trial in range(1, trials + 1):
        start = 1_000 * trial
        stimulus.extend([
            row("hardware_crossing", start, trial=trial, qpc_end=start + 10),
            row("focus_attempt", start + 30, trial=trial, command_tick32_ms=start + 30),
        ])
        observer.extend([
            row("crossing", start + 20, trial=trial, inside_hidden=not guarded),
            row("focus", start + 90, trial=trial, sample_tick32_ms=start + 90,
                challenger_foreground=False, front_restored=True, foreground_window="0xB0"),
        ])
        fixture.append(row("activation_attempt", start + 40, trial=trial,
                           role="fixture", attempt_id=trial, qpc_end=start + 50,
                           action="activate", native_dispatch=True, native_result=True,
                           status="accepted"))
        if guarded:
            stimulus[-1].update(recovery_command_qpc=start + 65, recovery_command_tick32_ms=start + 65)
            fixture.append(row("recovery_ack", start + 69, role="fixture",
                               attempt_id=trial, recovery_accepted=True))
        events.extend([
            row("foreground", start + 55, fixture=True, sink=False, tick32_ms=start + 45),
            row("foreground", start + 80, fixture=False, sink=True, tick32_ms=start + 75),
        ])
        hook.append(row("mouse_hook", start + 5, trial=trial, suppressed=True, duration_ns=700))

    end = 1_000 * (trials + 1)
    observer.append(row("done", end + 10, **integrity))
    stimulus.append(row("done", end))
    events.append(row("done", end + 10, **sink_foreground))
    fixture.append(row("done", end + 10, role="fixture", attempt_count=trials))
    hook.append(row("done", end + 10))
    return {"observer": observer, "stimulus": stimulus, "events": events,
            "fixture": fixture, "hook": hook}


class E3EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.baseline = capture("1" * 32, False, 1)
        self.guarded = capture("2" * 32, True, 3)
        trial_limit = patch("e3_evidence.TRIALS", 3)
        trial_limit.start()
        self.addCleanup(trial_limit.stop)
        self.directory = TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)

    def verify(self):
        root = Path(self.directory.name)
        paths = {}
        for phase, capture in (("baseline", self.baseline), ("guarded", self.guarded)):
            for name, rows in capture.items():
                if phase == "baseline" and name == "hook":
                    continue
                key = phase if name == "observer" else name if name == "hook" else f"{name}_{phase}"
                path = root / f"{key}.jsonl"
                path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
                paths[key] = path
        return check_e3(argparse.Namespace(case="ordinary", **paths))

    def test_each_guarded_attempt_is_independently_observed_and_timed(self):
        self.assertEqual(self.verify()["focus_attempts"], 3)

    def test_settled_sink_rows_alone_cannot_pass(self):
        self.guarded["events"][1:-1] = []
        with self.assertRaisesRegex(ValueError, "independent challenger acquisition"):
            self.verify()

    def test_one_observed_challenge_cannot_qualify_three_trials(self):
        del self.guarded["events"][3:5]
        with self.assertRaisesRegex(ValueError, "independent challenger acquisition"):
            self.verify()

    def test_fixture_native_attempt_is_required(self):
        self.guarded["fixture"][1]["native_dispatch"] = False
        with self.assertRaisesRegex(ValueError, "accepted native activation"):
            self.verify()

    def test_manual_or_unacknowledged_recovery_cannot_pass(self):
        del self.guarded["fixture"][2]
        with self.assertRaisesRegex(ValueError, "missing or unexpected authenticated recovery"):
            self.verify()

    def test_recovery_cannot_precede_the_independent_callback(self):
        # The native event occurred first, but its recorder callback did not.
        self.guarded["events"][1]["qpc"] = self.guarded["stimulus"][2]["recovery_command_qpc"] + 1
        with self.assertRaisesRegex(ValueError, "before independent acquisition"):
            self.verify()

    def test_cross_run_spliced_event_is_rejected(self):
        self.guarded["events"][3]["run_nonce"] = "1" * 32
        with self.assertRaisesRegex(ValueError, "nonce mismatch"):
            self.verify()

    def test_stale_native_event_callback_is_rejected(self):
        self.guarded["events"][3]["tick32_ms"] = 1045
        with self.assertRaisesRegex(ValueError, "outside their focus trial"):
            self.verify()

    def test_restoration_past_fixed_deadline_is_rejected(self):
        focus = self.guarded["observer"][2]
        focus.update(qpc=1531, sample_tick32_ms=1531)
        with self.assertRaisesRegex(ValueError, "restoration deadline"):
            self.verify()

    def test_forged_settled_sink_is_rejected(self):
        self.guarded["observer"][2]["foreground_window"] = "0xA0"
        with self.assertRaisesRegex(ValueError, "original sink"):
            self.verify()

    def test_callback_outside_hardware_slot_is_rejected(self):
        self.guarded["hook"][1]["qpc"] += 20
        with self.assertRaisesRegex(ValueError, "traced hardware attempt"):
            self.verify()

    def test_same_nonce_cannot_qualify_both_phases(self):
        for rows in self.guarded.values():
            for row in rows:
                row["run_nonce"] = "1" * 32
        with self.assertRaisesRegex(ValueError, "distinct run nonces"):
            self.verify()
