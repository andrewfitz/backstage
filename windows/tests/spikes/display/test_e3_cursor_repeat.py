from queue import Queue
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import run_e3_cursor_repeat as worker
from test_e3_loopback_guest import IDENTITY


TEST_DEVICE = "a" * 64


class Child:
    def __init__(self, name, timeline, rows):
        self.name = name
        self.timeline = timeline
        self.messages = Queue()
        self.rows = rows
        for row in rows:
            self.messages.put(row)

    def send(self, command):
        self.timeline.append((self.name, command))

    def join(self, _timeout):
        self.timeline.append((self.name, "join"))

    def finish(self):
        self.timeline.append((self.name, "close"))
        return {"name": self.name, "joined": True, "exit": 0, "errors": [], "forced": False}


class Setup:
    def __init__(self, timeline):
        self.timeline = timeline

    def verify(self, _bounds, stage_pointer=False):
        self.timeline.append(("sink", "fixed-reset" if stage_pointer else "verify"))


class MockWorker(worker.Repeat):
    def grant_lower_qpc(self):
        return self.last_qpc + 1

    def verify_position(self, expected):
        self.setup.timeline.append(("physical", tuple(expected)))


def fixture(phase):
    identity = dict(IDENTITY, phase=phase, trials=1 if phase == "baseline" else 2)
    common = {"run_nonce": identity["runNonce"], "cursor_mode": phase, "trial_count": identity["trials"],
              "qpc_frequency": 1_000_000_000, "front_integrity": 0x2000, "probe_integrity": 0x2000}
    for name in ("sink", "fixture"):
        role = identity[name]
        common.update({f"{name}_pid": role["pid"], f"{name}_birth_100ns": role["birth"],
                       f"{name}_window": role["hwnd"], f"{name}_thread": role["thread"]})

    def row(event, stamp, **values):
        return dict(common, event=event, qpc=stamp, **values)

    timeline = []
    return identity, timeline, row


class WorkerTests(unittest.TestCase):
    def test_raw_packet_reconstructs_native_tick_and_rejects_pregrant_or_wrong_device(self):
        lower = {"tick64Ms": (1 << 32) - 3, "qpc": 10, "monotonicNs": 20}
        upper = {"tick64Ms": (1 << 32) + 4, "qpc": 50, "monotonicNs": 60}
        packet = {"device": TEST_DEVICE, "delta": [-8, 0], "flags": 0, "buttonFlags": 0,
                  "messageTick32Ms": 1, "tick64Ms": (1 << 32) + 2, "qpc": 30, "monotonicNs": 40}
        self.assertEqual(worker.check_raw_packet(packet, TEST_DEVICE, lower, upper), (1 << 32) + 1)
        with self.assertRaisesRegex(RuntimeError, "after the issued grant"):
            worker.check_raw_packet(dict(packet, messageTick32Ms=(1 << 32)-3),
                                    TEST_DEVICE, lower, upper)
        with self.assertRaisesRegex(RuntimeError, "pinned mouse"):
            worker.check_raw_packet(dict(packet, device="different"), TEST_DEVICE, lower, upper)
        with self.assertRaisesRegex(RuntimeError, "pinned mouse"):
            worker.check_raw_packet(dict(packet, buttonFlags=1), TEST_DEVICE, lower, upper)

    def test_raw_registration_cleanup_is_idempotent_even_when_remove_fails(self):
        class FailingRemove:
            calls = 0

            def close(self):
                self.calls += 1
                raise RuntimeError("registration remove failed")

        raw = FailingRemove()
        witness = worker.BaselineRaw(raw, None, TEST_DEVICE, None, None, None, {})
        with self.assertRaisesRegex(RuntimeError, "registration remove failed"):
            witness.close()
        witness.close()
        self.assertEqual(raw.calls, 1)

    def test_disarmed_reset_follows_independent_crossing_and_lease_is_restored_before_close(self):
        identity, timeline, row = fixture("baseline")
        control = Child("control", timeline, [
            row("cursor-armed", 10, trial=1, x=0, y=32),
            row("cursor-crossing", 30, trial=1, x=-8, y=32, inside_hidden=True),
            row("cursor-reset-ready", 50, trial=1, x=-8, y=32, guard_armed=False),
            row("cursor-reset-observed", 60, trial=1, x=0, y=32, guard_armed=False),
            row("cursor-repeat-summary", 90, count=1, hook_p99_ns=None, cursor_only=True),
            row("done", 100),
            {"event": "production-cleanup", "data": worker.RESTORED},
        ])
        observer = Child("observer", timeline, [
            row("cursor-origin", 20, trial=1, x=0, y=32, inside_hidden=False, foreground_is_sink=True),
            row("crossing", 40, trial=1, x=-8, y=32, inside_hidden=True, foreground_is_sink=True),
            row("cursor-reset-observed", 70, trial=1, x=0, y=32, inside_hidden=False, foreground_is_sink=True),
            row("done", 80, x=0, y=32, inside_hidden=False, foreground_is_sink=True),
        ])
        events = Child("events", timeline, [{
            "event": "done", "run_nonce": identity["runNonce"], "qpc": 85,
            "sink_foreground": True, "fixture_foreground": False, "sink_window": "7",
            "sink_pid": identity["sink"]["pid"], "sink_birth_100ns": identity["sink"]["birth"],
            "fixture_pid": identity["fixture"]["pid"], "fixture_birth_100ns": identity["fixture"]["birth"],
        }])
        sink = Child("sink", timeline, [{"event": "done"}])
        repeat = MockWorker(identity, Setup(timeline), {}, row("ready", 1),
                            (control, observer, events, sink), [])
        self.assertFalse(repeat.arm(1)["callbackArmed"])
        self.assertEqual(repeat.sample(1)["resetPosition"], [0, 32])
        self.assertEqual(repeat.finish(), {"leaseRestored": True, "allChildrenJoined": True, "trials": 1})
        self.assertLess(timeline.index(("observer", "crossing 1")), timeline.index(("control", "reset 1")))
        self.assertLess(timeline.index(("control", "reset 1")), timeline.index(("sink", "fixed-reset")))
        self.assertLess(timeline.index(("observer", "done")), timeline.index(("control", "done")))
        self.assertLess(timeline.index(("events", "join")), timeline.index(("control", "done")))
        self.assertLess(timeline.index(("control", "join")), timeline.index(("sink", "finish " + IDENTITY["runNonce"])))

    def test_guarded_sample_requires_hook_qpc_before_controller_and_observer_crossings(self):
        identity, timeline, row = fixture("guarded-smoke")
        control = Child("control", timeline, [
            row("cursor-armed", 10, trial=1, x=0, y=32),
            row("mouse_hook", 25, trial=1, suppressed=True, qpc_end=30, duration_ns=5, target_x=-8, target_y=32),
            row("cursor-crossing", 40, trial=1, x=0, y=32, inside_hidden=False),
        ])
        observer = Child("observer", timeline, [
            row("cursor-origin", 20, trial=1, x=0, y=32, inside_hidden=False, foreground_is_sink=True),
            row("crossing", 45, trial=1, x=0, y=32, inside_hidden=False, foreground_is_sink=True),
        ])
        repeat = MockWorker(identity, Setup(timeline), {}, row("ready", 1),
                            (control, observer, None, None), [])
        self.assertTrue(repeat.arm(1)["callbackArmed"])
        self.assertEqual(repeat.sample(1)["durationNs"], 5)
        self.assertNotIn(("sink", "fixed-reset"), timeline)
        with self.assertRaisesRegex(RuntimeError, "incomplete"):
            repeat.finish()

    def test_build_reads_current_build_and_update_revision_from_the_64_bit_view(self):
        opened = []

        class Key:
            def __enter__(self):
                return self

            def __exit__(self, *_):
                return False

        values = {"CurrentBuildNumber": ("26100", 1), "UBR": (9974, 4)}
        registry = SimpleNamespace(
            HKEY_LOCAL_MACHINE="HKLM", KEY_READ=1, KEY_WOW64_64KEY=0x100,
            OpenKey=lambda root, path, access: opened.append((root, path, access)) or Key(),
            QueryValueEx=lambda _key, name: values[name])
        with patch.dict(sys.modules, {"winreg": registry}):
            self.assertEqual(worker.read_windows_build(), "26100.9974")
        self.assertEqual(opened, [("HKLM", r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", 0x101)])

    def test_unpinned_servicing_build_stops_before_any_child_or_listener(self):
        jobs = []
        config = {"windowsBuild": "26100.9974", "repeatMode": "cursor-repeat-baseline-1"}
        with patch.object(worker, "read_windows_build", return_value="26100.9711"), \
                patch.object(worker, "Child") as child, patch.object(worker, "bind_loopback") as listen:
            with self.assertRaisesRegex(Exception, "Windows servicing build"):
                worker.run(config, None, None, jobs, {})
        child.assert_not_called()
        listen.assert_not_called()
        self.assertEqual(jobs, [])


if __name__ == "__main__":
    unittest.main()
