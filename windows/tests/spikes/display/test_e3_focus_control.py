import unittest
from types import SimpleNamespace
from unittest.mock import patch

import check_e3_focus_control as checker
from check_e3_focus_control import verify
from run_e3_focus_control import PINS, run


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
                self.sent = []

            def expect(self, event, timeout=20):
                return next(row for row in self.rows if row["event"] == event)

            def send(self, command):
                self.sent.append(command)

            def join(self, timeout):
                pass

        nonce = self.controller[0]["run_nonce"]
        traces = {
            "controller": [
                {"event": "slot-ready", "run_nonce": nonce, "fixture_pid": 5,
                 "fixture_birth_100ns": 6},
                {"event": "ready"},
                *self.controller,
            ],
            "observer": self.observer,
            "sink": [{"event": "ready", "run_nonce": nonce, "sink_pid": 1,
                      "sink_birth_100ns": 2, "window": "0x300"}],
        }
        config = dict.fromkeys(PINS, "test pin")
        with patch("run_e3_focus_control.wait_for_owned_foreground"):
            jobs = []
            run(config, None, None, jobs, Child, checker)
            self.assertEqual(jobs[0].sent, ["bind 1", "focus", "yield", "done"])
            self.observer[1]["foreground_birth_100ns"] += 1
            jobs = []
            with self.assertRaisesRegex(RuntimeError, "exact owned activation"):
                run(config, None, None, jobs, Child, checker)
            self.assertEqual(jobs[0].sent, ["bind 1", "focus"])


if __name__ == "__main__":
    unittest.main()
