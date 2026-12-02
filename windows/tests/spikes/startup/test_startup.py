"""Portable assertions for the native startup evidence checks."""

from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Barrier, Lock
import unittest
from unittest.mock import patch

from run import check_diagnostics, check_native, check_sentinel, run_pair
from support import DisposableDaemon, daemon_task_suffix


def observed():
    caller = {
        "pid": 8, "session": 3, "integrity": 0x3000, "elevated": True, "user": "S-1-5-21-1001",
    }
    return {
        "caller": caller, "consoleSession": 3, "callerProcessSession": 3, "inputDesktop": "Default",
        "daemons": [caller | {"pid": 42, "integrity": 0x2000, "elevated": False}],
    }


def status():
    return {
        "ok": True, "home": "test-home", "version": "1.0.0", "mode": "automatic", "driver": {},
        "elevated": False, "session": {"id": "test", "from": "BACKSTAGE_SESSION"}, "managedApps": [],
        "settings": {"autoHide": True, "hotkey": "off", "startAtLogin": False, "autoSend": []},
        "daemon": {
            "pid": 42,
            "console": {"activeUnlockedConsole": True, "consoleDisplayOn": True, "sessionDisplayOn": True},
            "guard": {"qualified": False, "reason": "guard qualification pending"},
        },
    }


class StartupTests(unittest.TestCase):
    def test_concurrent_starts_agree_on_one_pid(self):
        entered = Barrier(2)

        def start(verb):
            self.assertEqual(verb, "start")
            entered.wait(timeout=2)
            return {"ok": True, "pid": 42}

        self.assertEqual(run_pair(start)[0], 42)
        pids = iter((41, 42))
        lock = Lock()

        def divergent(verb):
            with lock:
                return {"ok": True, "pid": next(pids)}

        with self.assertRaisesRegex(AssertionError, "different daemon PIDs"):
            run_pair(divergent)

    def test_native_facts_require_the_console_users_single_medium_daemon(self):
        baseline = observed()
        check_native(baseline, elevated=True, pid=42)
        for patch in ({"elevated": True}, {"integrity": 0x3000}, {"session": 4}, {"user": "other"}):
            with self.subTest(patch=patch):
                changed = deepcopy(baseline)
                changed["daemons"][0].update(patch)
                with self.assertRaisesRegex(AssertionError, "console user's"):
                    check_native(changed, elevated=True, pid=42)
        with self.assertRaisesRegex(AssertionError, "exactly one"):
            check_native(baseline | {"daemons": baseline["daemons"] * 2}, elevated=True, pid=42)

    def test_status_and_doctor_preserve_and_validate_provider_evidence(self):
        baseline = status()
        outcome = {}
        doctor = deepcopy(baseline)
        del doctor["daemon"]["guard"]
        check_diagnostics(baseline, doctor, 42, outcome)
        self.assertEqual(outcome["missingDiagnostics"], {"doctor": ["guard"]})
        doctor["daemon"]["console"]["consoleDisplayOn"] = False
        with self.assertRaisesRegex(AssertionError, "consoleDisplayOn"):
            check_diagnostics(baseline, doctor, 42, {})

    def test_sentinel_in_reply_or_utf16_file_fails(self):
        with TemporaryDirectory() as folder:
            output = Path(folder)
            check_sentinel(output, "sentinel", [b"safe"])
            with self.assertRaisesRegex(AssertionError, "CLI response"):
                check_sentinel(output, "sentinel", [b"sentinel"])
            (output / "leak.log").write_bytes("sentinel".encode("utf-16-le"))
            with self.assertRaisesRegex(AssertionError, "leak.log"):
                check_sentinel(output, "sentinel", [])

    def test_prepare_preserves_verified_task_and_verify_cleans_the_same_task(self):
        with TemporaryDirectory() as folder:
            home = Path(folder).resolve()
            cli = home / "backstage.exe"
            tray = home / "backstage-tray.exe"
            tray.touch()
            daemon = DisposableDaemon(home, cli)

            def offline():
                return {"ok": True, "home": str(home), "daemon": None}

            with patch("support.system_powershell", side_effect=["absent", "verified", "verified", "deleted"]) as task:
                daemon.preflight(offline)
                daemon.cleanup(offline, self.fail, keep_task=True)
                daemon.preflight(offline, prepared_task=True)
                daemon.cleanup(offline, self.fail)
            self.assertEqual([call.args[2] for call in task.call_args_list],
                             ["Preflight", "Inspect", "Inspect", "Cleanup"])
            for call in task.call_args_list:
                self.assertEqual(call.args[3:], ("-HomeSuffix", daemon_task_suffix(home),
                                                "-SuiteHome", str(home), "-Executable", tray))


if __name__ == "__main__":
    unittest.main()
