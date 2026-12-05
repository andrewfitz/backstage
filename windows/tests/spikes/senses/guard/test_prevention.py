import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from check import TEST_KEYS
from prevention import verify


def evidence(mode, index):
    nonce = f"{index:032x}"
    fixture = dict(fixture_pid=40 + index, fixture_birth_100ns=4000 + index,
                   fixture_window="0x50")
    sink = dict(sink_pid=50 + index, sink_birth_100ns=5000 + index, sink_window="0x60")

    def record(event, qpc, **fields):
        return dict(event=event, qpc=qpc, run_nonce=nonce, **fields)

    def target(event, qpc, **fields):
        return record(event, qpc, role="fixture", mode=mode,
                      qpc_frequency=10_000_000, **fixture, **fields)

    def trace(event, qpc, **fields):
        return record(event, qpc, mode=mode, qpc_frequency=10_000_000, **fields)

    def foreground(qpc, challenge):
        fields = {"fixture_window": fixture["fixture_window"]} if challenge else {}
        return record("foreground", qpc, tick32_ms=qpc, fixture=challenge,
                      sink=not challenge, **fields)

    event_boundary = {
        **sink, "fixture_pid": fixture["fixture_pid"],
        "fixture_birth_100ns": fixture["fixture_birth_100ns"],
        "fixture_foreground": False, "sink_foreground": True,
    }
    sink_boundary = {key: value for key, value in sink.items() if key != "sink_window"}
    sink_boundary["window"] = "60"

    key_rows = [record("ready", 4, **sink_boundary)]
    event_rows = [record("ready", 5, **event_boundary)]
    guarded, unguarded = mode == "guarded", mode == "unguarded"
    target_rows = [target("ready", 3, fixture_foreground=False, cooperative_placement=guarded)]
    stimulus_rows = [trace("ready", 10)]

    for trial, letter in enumerate("as", start=1):
        start = 10 + 20 * trial
        dispatch_time = start - 6
        fixture_start = start - 5
        dispatch = {}
        if mode != "baseline":
            dispatch = {"attempt_command_qpc": dispatch_time, "attempt_command_tick32": dispatch_time}
            target_rows.append(target("activation_attempt", fixture_start,
                                      attempt_id=trial, qpc_end=fixture_start + 1,
                                      action="activate", native_dispatch=True,
                                      native_result=unguarded, fixture_foreground=unguarded,
                                      status="accepted" if unguarded else "denied"))
        stimulus_rows.append(trace("physical_key", start, qpc_end=start + 5,
                                   trial=trial, letter=letter, physical_start_tick32=start,
                                   **dispatch))
        if unguarded:
            event_rows.extend([foreground(start - 3, True), foreground(start + 6, False)])
        for edge, down in enumerate((True, False), start=1):
            if unguarded:
                target_rows.append(target("key_edge", start + edge, down=down))
            else:
                vk, scan = TEST_KEYS[letter]
                key_rows.append(dict(event="key", qpc=start + edge, run_nonce=nonce, vk=vk, scan=scan,
                                     repeat=1, extended=False, down=down))
    stimulus_rows.append(trace("done", 65))
    event_rows.append(record("done", 70, **event_boundary))
    key_rows.append(record("done", 73, **sink_boundary))
    target_rows.append(target("done", 74, cooperative_placement=guarded,
                              key_downs=2 if unguarded else 0,
                              key_ups=2 if unguarded else 0,
                              attempt_count=0 if mode == "baseline" else 2,
                              text="as" if unguarded else ""))
    return dict(keys=key_rows, events=event_rows, fixture=target_rows, stimulus=stimulus_rows)


class PreventionTests(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.phases = {mode: evidence(mode, index)
                       for index, mode in enumerate(("baseline", "unguarded", "guarded"), 1)}

    def run_checker(self):
        for mode, logs in self.phases.items():
            directory = self.root / mode
            directory.mkdir()
            for name, rows in logs.items():
                content = "\n".join(map(json.dumps, rows))
                (directory / f"{name}.jsonl").write_text(content, encoding="utf-8")
        return verify(self.root, "as")

    def test_paired_prevention_proof(self):
        result = self.run_checker()
        self.assertEqual(result["verified_key_messages"], 4)

    def test_native_dispatch_is_required_in_guarded_path(self):
        self.phases["guarded"]["fixture"][1]["native_dispatch"] = False
        with self.assertRaisesRegex(ValueError, "failed to reach Windows"):
            self.run_checker()

    def test_rejects_hook_that_did_not_stay_active(self):
        self.phases["guarded"]["fixture"][-1]["cooperative_placement"] = False
        with self.assertRaisesRegex(ValueError, "required hook state"):
            self.run_checker()

    def test_rejects_spliced_recorder_identity(self):
        self.phases["guarded"]["events"][0]["sink_birth_100ns"] += 1
        with self.assertRaisesRegex(ValueError, "different process"):
            self.run_checker()

    def test_rejects_foreground_row_from_another_run(self):
        self.phases["unguarded"]["events"][1]["run_nonce"] = "0" * 32
        with self.assertRaisesRegex(ValueError, "run nonce mismatch"):
            self.run_checker()

    def test_rejects_dropped_event_from_another_run(self):
        self.phases["unguarded"]["events"].insert(1, {
            "event": "cursor", "qpc": 20, "run_nonce": "0" * 32,
        })
        with self.assertRaisesRegex(ValueError, "run nonce mismatch"):
            self.run_checker()

    def test_rejects_foreground_observation_for_a_different_owned_window(self):
        self.phases["unguarded"]["events"][1]["fixture_window"] = "0x99"
        with self.assertRaisesRegex(ValueError, "different challenger window"):
            self.run_checker()

    def test_rejects_missing_independent_foreground_observation(self):
        del self.phases["unguarded"]["events"][1]
        with self.assertRaisesRegex(ValueError, "no independent challenger acquisition"):
            self.run_checker()

    def test_rejects_late_callback_for_an_earlier_transition(self):
        self.phases["unguarded"]["events"][1]["tick32_ms"] = 22
        with self.assertRaisesRegex(ValueError, "preceded the traced activation"):
            self.run_checker()

    def test_rejects_attempt_outside_recorded_trigger(self):
        self.phases["guarded"]["fixture"][1]["qpc"] -= 2
        with self.assertRaisesRegex(ValueError, "missing from its traced interval"):
            self.run_checker()

    def test_rejects_attempt_outside_independent_capture(self):
        self.phases["guarded"]["events"][0]["qpc"] = 28
        with self.assertRaisesRegex(ValueError, "complete stimulus interval"):
            self.run_checker()

    def test_rejects_key_outside_physical_slot(self):
        self.phases["guarded"]["keys"][1]["qpc"] = 29
        with self.assertRaisesRegex(ValueError, "inexact or unobserved key pair"):
            self.run_checker()

    def test_rejects_duplicate_hardware_delivery(self):
        keys = self.phases["guarded"]["keys"]
        keys.insert(2, dict(keys[1]))
        with self.assertRaisesRegex(ValueError, "sink stream differs"):
            self.run_checker()

    def test_rejects_key_record_spliced_from_another_run(self):
        self.phases["guarded"]["keys"][1]["run_nonce"] = "0" * 32
        with self.assertRaisesRegex(ValueError, "run nonce mismatch"):
            self.run_checker()

    def test_rejects_guarded_challenger_text(self):
        self.phases["guarded"]["fixture"][-1]["text"] = "a"
        with self.assertRaisesRegex(ValueError, "challenger text differs"):
            self.run_checker()

    def test_rejects_guarded_foreground_acquisition(self):
        events = self.phases["guarded"]["events"]
        events.insert(1, {
            "event": "foreground", "qpc": 27, "run_nonce": events[0]["run_nonce"],
            "tick32_ms": 27, "fixture": True, "sink": False, "fixture_window": "0x50",
        })
        with self.assertRaisesRegex(ValueError, "focus left"):
            self.run_checker()


if __name__ == "__main__":
    unittest.main()
