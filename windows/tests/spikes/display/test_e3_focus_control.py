import unittest
from contextlib import nullcontext
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

import check_e3_focus_control as checker
from check_e3_focus_control import verify, verify_repeat
from run_e3_cursor import write_json
from run_e3_focus_control import PINS, activate_owned_sink, run, wait_for_owned_foreground


class FocusControlEvidence(unittest.TestCase):
    def setUp(self):
        nonce = {"run_nonce": "1" * 32}
        sink = {"foreground_pid": 1, "foreground_birth_100ns": 2,
                "foreground_window": "0x300", "foreground_thread": 4}
        challenger = {"foreground_pid": 5, "foreground_birth_100ns": 6,
                      "foreground_window": "0x700", "foreground_thread": 8}
        fixture = {"fixture_pid": 5, "fixture_birth_100ns": 6, "fixture_window": "0x700"}

        def observed(event, qpc, actor):
            return dict(nonce, event=event, qpc=qpc, qpc_frequency=1000,
                        foreground_integrity=0x2000, **actor)

        def control(event, qpc, end):
            return dict(nonce, **fixture, event=event, qpc=qpc, qpc_end=end,
                        qpc_frequency=1000, mode="focus-control", attempt_id=1)

        attempt = control("activation_attempt", 20, 25)
        attempt.update(native_dispatch=True, native_result=True, fixture_foreground=True)
        self.controller = [
            observed("fixture-yield-initial-sink", 10, sink),
            attempt,
            observed("guard-interruption-observed", 30, challenger),
            control("fixture-self-yield", 50, 55),
            observed("sink-after-fixture-yield", 60, sink),
            observed("fixture-yield-final-sink", 80, sink),
            {"event": "done"},
        ]
        self.observer = [
            observed("ready", 8, sink),
            observed("foreground", 27, challenger),
            observed("foreground", 58, sink),
            observed("done", 70, sink),
        ]

    def test_accepts_only_diagnostic_attribution(self):
        result = verify(self.controller, self.observer)
        self.assertEqual(result["diagnostic"], "guard interruption followed by fixture self-yield")
        self.assertEqual(result["settled_elapsed_qpc"], 10)
        self.assertNotIn("qualified", result)

    def repeated(self):
        initial, attempt, notice, release, settled, final, done = self.controller
        ready, taken, restored, recorded_done = self.observer
        control = [initial]
        independent = [ready]
        for trial in (1, 2):
            offset = (trial - 1) * 100
            begin = dict(initial, event="focus-cycle-started", qpc=15)
            dispatch = dict(notice, event="focus-cycle-recovery-dispatch", qpc=40)
            cycle = [begin, dict(attempt, mode="focus-repeat"), notice, dispatch,
                     dict(release, mode="focus-repeat"), settled]
            if trial == 1:
                cycle.extend([
                    dict(release, event="fixture-rearmed", qpc=62, mode="focus-repeat"),
                    dict(settled, event="focus-cycle-rearmed", qpc=64),
                ])
            for row in cycle:
                row = dict(row, qpc=row["qpc"] + offset, tick32_ms=row["qpc"] + offset, attempt_id=trial)
                if "qpc_end" in row:
                    row["qpc_end"] += offset
                control.append(row)
            independent.extend([dict(taken, qpc=taken["qpc"] + offset, tick32_ms=taken["qpc"] + offset),
                                dict(restored, qpc=restored["qpc"] + offset, tick32_ms=restored["qpc"] + offset)])
        return control + [dict(final, qpc=180), done], independent + [dict(recorded_done, qpc=170)]

    def test_repeated_focus_rejects_restoration_or_rearm_from_a_different_identity(self):
        control, independent = self.repeated()
        self.assertEqual(verify_repeat(control, independent, 2)["focus_cycles"], 2)
        control[7]["fixture_birth_100ns"] += 1
        with self.assertRaisesRegex(ValueError, "changed fixture identity"):
            verify_repeat(control, independent, 2)

    def test_repeat_recovery_cannot_dispatch_before_the_independent_callback(self):
        control, independent = self.repeated()
        independent[1]["qpc"] = 41
        with self.assertRaisesRegex(ValueError, "was reordered"):
            verify_repeat(control, independent, 2)

    def test_rejects_unobserved_acquisition_even_with_controller_claim(self):
        self.observer.pop(1)
        with self.assertRaisesRegex(ValueError, "transitions"):
            verify(self.controller, self.observer)

    def test_rejects_wrong_process_birth_and_cross_run(self):
        self.observer[1]["foreground_birth_100ns"] += 1
        with self.assertRaisesRegex(ValueError, "challenger identity"):
            verify(self.controller, self.observer)
        self.observer[1]["run_nonce"] = "2" * 32
        with self.assertRaisesRegex(ValueError, "nonce"):
            verify(self.controller, self.observer)

    def test_rejects_yield_without_terminal_guard_notice(self):
        self.controller.pop(2)
        with self.assertRaisesRegex(ValueError, "guard-interruption"):
            verify(self.controller, self.observer)

    def test_rejects_late_independent_restoration(self):
        self.observer[2]["qpc"] = 551
        self.observer[3]["qpc"] = 552
        self.controller[-2]["qpc"] = 553
        with self.assertRaisesRegex(ValueError, "500 ms"):
            verify(self.controller, self.observer)

    def test_runner_sends_yield_only_after_the_independent_exact_challenger(self):
        class Child:
            def __init__(self, stage, output, name, image, args):
                self.name = name
                self.process = SimpleNamespace(pid=1)
                self.rows = traces[name]
                self.pending = iter(self.rows)
                self.sent = []

            def expect(self, event, timeout=20):
                return next(row for row in self.pending if row["event"] == event)

            def send(self, command):
                self.sent.append(command)

            def join(self, timeout):
                pass

        nonce = self.controller[0]["run_nonce"]
        traces = {
            "controller": [
                {"event": "slot-ready", "run_nonce": nonce, "fixture_pid": 5,
                 "fixture_birth_100ns": 6, "bounds": {}},
                {"event": "ready"},
                *self.controller,
            ],
            "observer": self.observer,
            "sink": [{"event": "ready", "run_nonce": nonce, "sink_pid": 1,
                      "sink_birth_100ns": 2, "window": "0x300"}],
        }
        config = dict.fromkeys(PINS, "test pin")
        config["setupMode"] = "manual-owned"
        with patch("run_e3_focus_control.wait_for_owned_foreground"):
            jobs = []
            run(config, None, None, jobs, Child, checker, lambda *args: None, None)
            self.assertEqual(jobs[0].sent, ["bind 1", "focus", f"yield {nonce}", "done"])
            self.assertEqual(jobs[1].sent, [f"finish {nonce}"])
            self.assertEqual(jobs[2].sent, [f"finish {nonce}"])
            self.observer[1]["foreground_birth_100ns"] += 1
            jobs = []
            with self.assertRaisesRegex(RuntimeError, "exact owned activation"):
                run(config, None, None, jobs, Child, checker, lambda *args: None, None)
            self.assertEqual(jobs[0].sent, ["bind 1", "focus"])
            self.observer[1]["foreground_birth_100ns"] -= 1
            self.observer[2]["foreground_birth_100ns"] += 1
            jobs = []
            with self.assertRaisesRegex(RuntimeError, "original sink return"):
                run(config, None, None, jobs, Child, checker, lambda *args: None, None)
            self.assertEqual(jobs[0].sent, ["bind 1", "focus", f"yield {nonce}"])
            self.assertEqual(jobs[1].sent, [])

    def test_atomically_publishes_both_ready_receipts_before_observing_a_click(self):
        import json

        checked = []
        setup = SimpleNamespace(
            pid=1, birth=2, thread=4, hwnd=0x300,
            physical_coordinates=nullcontext,
            primary_sink_snapshot=lambda: (
                dict(left=0, top=0, right=400, bottom=170), SimpleNamespace(x=200, y=85)
            ),
            foreground=lambda: next(foreground),
            check_fallback_point=checked.append,
        )
        foreground = iter([0, setup.hwnd])
        nonce = self.controller[0]["run_nonce"]
        slot = {"event": "slot-ready", "run_nonce": nonce, "fixture_pid": 5,
                "fixture_birth_100ns": 6, "bounds": dict(x=-1920, y=0, width=1920, height=1080)}
        sink = {"event": "ready", "run_nonce": nonce, "sink_pid": setup.pid,
                "sink_birth_100ns": setup.birth, "window": "0x300"}
        with TemporaryDirectory() as directory:
            output = Path(directory)
            wait_for_owned_foreground(setup, slot, sink, output, write_json)
            self.assertEqual([path.name for path in output.iterdir()], ["sink-click-target.json"])
            report = json.loads((output / "sink-click-target.json").read_bytes())
        self.assertEqual(report["controller_slot_ready"], slot)
        self.assertEqual(report["sink_ready"], sink)
        self.assertEqual(report["physical_client_point"], [200, 85])
        self.assertEqual(len(checked), 1)

    def test_native_setup_requires_exact_foreground_without_pointer_motion(self):
        requests = []
        reports = []
        setup = SimpleNamespace(
            hwnd=0x300, thread=4, physical_coordinates=nullcontext,
            primary_sink_snapshot=lambda: ({"left": 0}, None),
            physical_cursor=lambda: next(pointer),
            foreground=lambda: next(foreground),
            request_owned_foreground=lambda: requests.append(0x300) or True,
        )
        slot = {"run_nonce": "1" * 32, "bounds": dict(x=-100, y=0, width=100, height=100)}
        with TemporaryDirectory() as directory:
            output = Path(directory)
            pointer = iter([(20, 40), (20, 40)])
            foreground = iter([0, setup.hwnd])
            activate_owned_sink(setup, slot, {}, output, lambda path, row: reports.append(row))
            self.assertEqual(requests, [setup.hwnd])
            self.assertTrue(reports[0]["owned_foreground_observed"])
            pointer = iter([(20, 40), (21, 40)])
            foreground = iter([0, setup.hwnd])
            with self.assertRaisesRegex(RuntimeError, "unchanged pointer"):
                activate_owned_sink(setup, slot, {}, output, lambda path, row: reports.append(row))
            self.assertEqual(requests, [setup.hwnd, setup.hwnd])
            self.assertNotEqual(reports[-1]["pointer_before"], reports[-1]["pointer_after"])


if __name__ == "__main__":
    unittest.main()
